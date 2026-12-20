import { describe, it } from 'vitest';

describe('FinalizationRegistry is unsupported', () => {
  it('test FinalizationRegistry is unsupported', async () => {
    // @ts-expect-error: test FinalizationRegistry is not supported
    globalThis.FinalizationRegistry = undefined;
    const { default: helper } = await import('../../helpers/helper');
    const { JavaScript } = helper;
    const { Parser } = await import('../../../src');
    const parser = new Parser();
    parser.setLanguage(JavaScript);
    const tree = parser.parse('1+1')!;
    const copyTree = tree.copy();
    const cursor = tree.walk();
    const copyCursor = cursor.copy();
    parser.delete();
    tree.delete();
    copyTree.delete();
    cursor.delete();
    copyCursor.delete();
  });
});

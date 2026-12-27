import { Session } from 'node:inspector';

import { expect, it, vi } from 'vitest';

const collected = vi.fn();
class Finalizer<T> extends FinalizationRegistry<T> {
  constructor(handler: (value: T) => void) {
    super((value) => {
      handler(value);
      collected();
    });
  }
}

globalThis.FinalizationRegistry = Finalizer;
const { default: helper } = await import('../../helpers/helper');
const { Parser } = await import('../../../src');

it('unregisters each resource on explicit deletion', () => {
  using unregister = vi.spyOn(Finalizer.prototype, 'unregister');
  for (const resource of createResources()) {
    resource.delete();
    expect(unregister).toHaveLastReturnedWith(true);
  }
  expect(unregister).toHaveBeenCalledTimes(5);
});

it('finalizes unreachable resources without explicit deletion', async () => {
  const session = new Session();
  session.connect();
  try {
    createResources();
    await vi.waitFor(
      () => {
        session.post('HeapProfiler.collectGarbage');
        expect(collected).toHaveBeenCalledTimes(5);
      },
      { timeout: 4000 }
    );
  } finally {
    session.disconnect();
  }
});

function createResources(): { delete(): void }[] {
  const parser = new Parser().setLanguage(helper.JavaScript);
  const tree = parser.parse('1+1')!;
  const cursor = tree.walk();
  return [parser, tree, tree.copy(), cursor, cursor.copy()];
}

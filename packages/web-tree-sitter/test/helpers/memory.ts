import { EventEmitter } from 'node:events';
import { Session } from 'node:inspector';

const session = new Session();
session.connect();

export function gc(): void {
  session.post('HeapProfiler.collectGarbage');
}

// oxlint-disable-next-line unicorn/prefer-event-target -- Tests use the Node once and emit API.
export const event = new EventEmitter();

export class Finalizer<T> extends FinalizationRegistry<T> {
  constructor(handler: (value: T) => void) {
    super((value) => {
      handler(value);
      event.emit('gc');
    });
  }
}

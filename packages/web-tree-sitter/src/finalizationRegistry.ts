export function newFinalizer<T>(handler: (value: T) => void): FinalizationRegistry<T> | undefined {
  try {
    return new FinalizationRegistry(handler);
  } catch (error) {
    console.error('Unsupported FinalizationRegistry:', error);
    return;
  }
}

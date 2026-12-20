// oxlint-disable unicorn/no-null -- The published parser API represents absent languages, nodes, and callbacks with null.
/// <reference types="emscripten" preserve="true" />
import createModule, { type MainModule } from '../lib/web-tree-sitter';

export let Module: MainModule | null = null;

/** Options for {@link Parser.init}. */
export interface ParserInitOptions extends Partial<EmscriptenModule> {
  /**
   * The precompiled `web-tree-sitter.wasm` module. Pass it where compiling Wasm from bytes at run time is not
   * allowed, such as in Cloudflare Workers, which provide an imported `.wasm` file as a `WebAssembly.Module`.
   */
  wasmModule?: WebAssembly.Module;

  /** The memory imported by `web-tree-sitter.wasm`. */
  wasmMemory?: WebAssembly.Memory;
}

/**
 * @internal
 *
 * Initialize the Tree-sitter Wasm module. This should only be called by the {@link Parser} class via {@link Parser.init}.
 */
export async function initializeBinding(options?: ParserInitOptions): Promise<MainModule> {
  if (Module) return Module;
  const { wasmModule, ...moduleOptions } = options ?? {};
  if (!wasmModule) return (Module ??= await createModule(moduleOptions));

  // Emscripten gives `instantiateWasm` no way to report a failure, so its initialization would never settle;
  // the failure is raced against it instead.
  const instantiationFailure = new Promise<never>((_resolve, reject) => {
    moduleOptions.instantiateWasm = (imports, receiveInstance) => {
      WebAssembly.instantiate(wasmModule, imports)
        .then((instance) => {
          // Emscripten reads the dynamic-linking metadata from the module passed with the instance, so both are passed.
          return (receiveInstance as (instance: WebAssembly.Instance, module: WebAssembly.Module) => void)(
            instance,
            wasmModule
          );
        })
        .catch(reject);
      return {};
    };
  });
  return (Module ??= await Promise.race([createModule(moduleOptions), instantiationFailure]));
}

/**
 * @internal
 *
 * Checks if the Tree-sitter Wasm module has been initialized.
 */
export function checkModule(): boolean {
  return !!Module;
}

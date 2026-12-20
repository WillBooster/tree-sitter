# Contributing

## Code of Conduct

Contributors to Tree-sitter should abide by the [Contributor Covenant][covenant].

## Developing Web-tree-sitter

### Prerequisites

To make changes to Web-tree-sitter, you should have:

1. A [Rust toolchain][rust], for running the xtasks necessary to build the library.
2. Git and [ghq](https://github.com/x-motemen/ghq), with [GitHub SSH authentication](https://docs.github.com/en/authentication/connecting-to-github-with-ssh).
3. Node.js and Bun from the repository’s mise configuration.
4. Either [Emscripten][emscripten], [Docker][docker], or [podman][podman] for
   compiling the library to Wasm.

### Building

Clone the repository:

```sh
ghq get -p WillBooster/tree-sitter
cd "$(ghq root)/github.com/WillBooster/tree-sitter"
```

Install the necessary dependencies:

```sh
mise install
mise exec -- bun install --frozen-lockfile
cd packages/web-tree-sitter
```

Build the library:

```sh
mise exec -- bun run build
```

Note that the build process requires a Rust toolchain to be installed. If you don't have one installed, you can install it
by visiting the [Rust website][rust] and following the instructions there.

If you use a local Emscripten installation, it must match the [version pinned in this repository][emscripten-version].

> [!NOTE]
> By default, the build process emits an ES6 module. For a CommonJS module, set `CJS` to `true` when building.
>
> In a POSIX shell, run `CJS=true mise exec -- bun run build`.
>
> On Windows, run `cmd /d /c 'set CJS=true&& mise exec -- bun run build'` from PowerShell. The [child shell](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/cmd) confines `CJS` to that build.

> [!TIP]
> To build the library with debug information, you can run `mise exec -- bun run build:debug`. The `CJS` environment variable is still
> taken into account.

Run `mise exec -- bun run build:release` to build both module formats in debug and release mode, generate declarations, and check the npm package contents.

### Putting it together

#### The C side

There are several components that come together to build the final JS and Wasm files. First, we use `emscripten` in our
xtask located at `crates/xtask/src/build_wasm.rs` from the root directory to compile the Wasm files. This Wasm module is output into the
local `lib` folder, and is used only in [`src/bindings.ts`][bindings.ts] to handle loading the Wasm module. The C code that
is compiled into the Wasm module is located in at [`lib/tree-sitter.c`][tree-sitter.c], and contains all the necessary
glue code to interact with the JS environment. If you need to update the imported functions from the tree-sitter library,
or anywhere else, you must update [`lib/exports.txt`][exports.txt]. Lastly, the type information for the Wasm module is
located at [`lib/web-tree-sitter.d.ts`][tree-sitter.d.ts], and can be updated by running `mise exec -- cargo xtask build-wasm --emit-tsd`
from the root directory.

#### The TypeScript side

The TypeScript library is a higher level abstraction over the Wasm module, and is located in `src`. This is where the
public API is defined, and where the Wasm module is loaded and initialized. The TypeScript library is built into an ES6
(or CommonJS) module for Node.js and, in the release ES6 build, a second module for browsers and Cloudflare Workers
without the Node.js-only code paths (`web-tree-sitter.web.js`, selected by the `browser` and `workerd` export
conditions). Both are output into the same directory as `package.json`. If you need to update the public API, you can do
so by editing the files in `src`.

If you make changes to the library that require updating the type definitions, such as adding a new public API method,
you should run:

```sh
mise exec -- bun run build:dts
```

[`script/generateDts.js`](script/generateDts.js) bundles the runtime declarations with Rolldown and copies the grammar DSL
source from `crates/generate/src/dsl.d.ts` into the package. Edit that generator-side source when changing the DSL types.
`mise exec -- bun run test:types` checks the package exports in CommonJS and ESM consumers, including a grammar that binds the
CLI-injected globals and an invalid-input diagnostic. Oxlint checks extracted
DSL helpers for receiver restrictions. Declaration maps for the runtime API support editor navigation into `src`.

Run `mise exec -- bun run lint` for type-aware Oxlint checks and `mise exec -- bun run format` to format the web sources with Bun.

Legacy `moduleResolution: node10` consumers use `typesVersions` in `package.json`. The consumer checks use
NodeNext resolution; verify the legacy mapping separately when changing it.

This TypeScript code is then compiled into these JavaScript files with `esbuild`. The build configuration for this can
be found in [`script/build.ts`][build.ts], but this shouldn't need to be updated. This step is responsible for emitting
the final JS and Wasm files that are shipped with the library, as well as their sourcemaps.

### Testing

Before you can run the tests, you need to fetch and build some upstream grammars that are used for testing.
Run this in the root of the repository:

```sh
mise exec -- cargo xtask fetch-fixtures
```

Then regenerate their parsers with this repository's CLI, because the runtime rejects the parsers that the upstream
grammars ship, and build the Wasm modules. This command does both:

```sh
mise exec -- cargo xtask generate-fixtures --wasm
```

Now, you can run the tests. They load the built package, so build it first with `mise exec -- bun run build`. In the
`packages/web-tree-sitter` directory, run:

```sh
mise exec -- bun run test
```

The browser tests run in Chromium, which Playwright needs to install once:

```sh
mise exec -- bun run playwright install --with-deps chromium
mise exec -- bun run test:browser
```

> [!NOTE]
> We use `vitest` to run the tests. If you want to run a specific test, you can use the `-t` flag to pass in a pattern.
> If you want to run a specific file, you can just pass the name of the file as is. For example, to run the `parser` tests
> in `test/debug/wasm/parser.test.ts`, you can run `mise exec -- bun run test parser`. To run tests that have the name `descendant` somewhere, run
> `mise exec -- bun run test -- -t descendant`.
>
> For coverage information, you can run `mise exec -- bun run test -- --coverage`.

### Debugging

You might have noticed that when you ran `mise exec -- bun run build`, the build process generated a couple of [sourcemaps][sourcemap]:
`web-tree-sitter.js.map`, `web-tree-sitter.web.js.map`, and `web-tree-sitter.wasm.map`. These sourcemaps can be used to debug the library in the browser, and are
shipped with the library on NPM.

#### Tweaking the Emscripten build

If you're trying to tweak the Emscripten build, or are trying to debug an issue, the code for this lies in `crates/xtask/src/build_wasm.rs`
file mentioned earlier, namely in the `compile_wasm` function.

[bindings.ts]: src/bindings.ts
[build.ts]: script/build.ts
[covenant]: https://www.contributor-covenant.org/version/1/4/code-of-conduct
[docker]: https://www.docker.com
[emscripten]: https://emscripten.org
[emscripten-version]: ../../crates/loader/emscripten-version
[exports.txt]: lib/exports.txt
[podman]: https://podman.io
[rust]: https://www.rust-lang.org/tools/install
[sourcemap]: https://developer.mozilla.org/en-US/docs/Glossary/Source_map
[tree-sitter.c]: lib/tree-sitter.c
[tree-sitter.d.ts]: lib/web-tree-sitter.d.ts

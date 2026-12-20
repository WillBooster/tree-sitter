// oxlint-disable unicorn/no-null -- Emscripten uses null for absent runtime callbacks and source-map roots.
import { execFileSync } from 'node:child_process';
import { copyFile, readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';

import { build, type Plugin } from 'esbuild';
import { z } from 'zod';

const withoutNodeBuiltins: Plugin = {
  name: 'without-node-builtins',
  setup(build) {
    build.onResolve({ filter: /^(?:node:)?(fs\/promises|module)$/ }, (args) => ({
      path: args.path,
      namespace: 'node-builtin',
    }));
    build.onLoad({ filter: /.*/, namespace: 'node-builtin' }, (args) => ({
      contents: `const unavailable = () => { throw new Error(${JSON.stringify(`${args.path} is not available here`)}); };
export const createRequire = unavailable;
export const readFile = unavailable;
export default {};`,
      loader: 'js',
    }));
  },
};

const release = process.argv.includes('--release');
const wasm = 'web-tree-sitter.wasm';
const mapSchema = z.looseObject({ sources: z.array(z.string()), sourcesContent: z.array(z.string().nullable()) });

for (const project of ['.', 'test/debug/browser']) {
  execFileSync(process.execPath, ['node_modules/typescript/bin/tsc', '-p', project, '--noEmit'], { stdio: 'inherit' });
}

// Emscripten replaces the shared binary and removes the other loader. Leave the release ESM loader for Vitest.
for (const debug of release ? [true, false] : [process.argv.includes('--debug')]) {
  const directory = debug ? 'debug/' : '';
  for (const cjs of release ? [true, false] : [process.env.CJS === 'true']) {
    execFileSync('cargo', ['xtask', 'build-wasm', ...(debug ? ['--debug'] : [])], {
      cwd: '../..',
      stdio: 'inherit',
      env: { ...process.env, CJS: String(cjs) },
    });
    await bundle(directory, cjs, false);
    if (!debug && !cjs) await bundle(directory, false, true);
  }
  await copyFile(`lib/${wasm}`, directory + wasm);
  await writeMap(directory);
}

async function bundle(directory: string, cjs: boolean, browser: boolean): Promise<void> {
  const extension = cjs ? 'cjs' : 'js';
  await build({
    entryPoints: ['src/index.ts'],
    bundle: true,
    platform: browser ? 'neutral' : 'node',
    resolveExtensions: ['.ts', '.js', cjs ? '.cjs' : '.mjs'],
    // Workers with nodejs_compat expose process but must still use the browser loader.
    define: browser ? { process: 'undefined', 'globalThis.process': 'undefined' } : {},
    plugins: browser ? [withoutNodeBuiltins] : [],
    outfile: `${directory}web-tree-sitter${browser ? '.web' : ''}.${extension}`,
    format: cjs ? 'cjs' : 'esm',
    sourcemap: true,
    minify: !directory,
    keepNames: Boolean(directory),
    footer: cjs ? { js: 'module.exports.default = module.exports;' } : {},
  });
}

async function writeMap(directory: string): Promise<void> {
  const map = mapSchema.parse(JSON.parse(await readFile(`lib/${wasm}.map`, 'utf8')));
  const roots = ['lib', '../../lib/src', '../../lib/include'].map((dir) => path.resolve(dir) + path.sep);
  // Mappings reference source indices, so keep the SDK slots even when omitting their content.
  map.sources = map.sources.map((source, index) => {
    const file = path.resolve('lib', source);
    const root = roots.find((dir) => file.startsWith(dir));
    if (root) return (directory ? '../lib/' : 'lib/') + file.slice(root.length).replaceAll(path.sep, '/');
    map.sourcesContent[index] = null;
    return source;
  });
  await writeFile(`${directory}${wasm}.map`, JSON.stringify(map));
}

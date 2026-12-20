import path from 'node:path';

import { Language, Parser } from '../../src';

// https://github.com/tree-sitter/tree-sitter/blob/master/xtask/src/fetch.rs#L15
export type LanguageName =
  | 'bash'
  | 'c'
  | 'cpp'
  | 'embedded-template'
  | 'error-types'
  | 'go'
  | 'html'
  | 'java'
  | 'javascript'
  | 'jsdoc'
  | 'json'
  | 'php'
  | 'python'
  | 'ruby'
  | 'rust'
  | 'typescript'
  | 'tsx';

function languageURL(name: LanguageName): string {
  const basePath = process.cwd();
  return path.join(basePath, `../../target/release/tree-sitter-${name}.wasm`);
}

await Parser.init();
export default {
  languageURL,
  C: await Language.load(languageURL('c')),
  EmbeddedTemplate: await Language.load(languageURL('embedded-template')),
  ErrorTypes: await Language.load(languageURL('error-types')),
  HTML: await Language.load(languageURL('html')),
  JavaScript: await Language.load(languageURL('javascript')),
  JSON: await Language.load(languageURL('json')),
  Python: await Language.load(languageURL('python')),
  Rust: await Language.load(languageURL('rust')),
};

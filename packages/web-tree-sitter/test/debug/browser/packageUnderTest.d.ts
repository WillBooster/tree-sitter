// Browser tests load the built package; type checking uses its sources before build artifacts exist.
declare module '@willbooster/web-tree-sitter' {
  const runtime: typeof import('../../../src');
  export = runtime;
}

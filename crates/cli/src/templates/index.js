import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../..", import.meta.url));

// Both standalone requires must stay relative so Bun embeds the addon and node-type metadata.
const isStandaloneBun = typeof Bun !== "undefined" && Bun.isStandaloneExecutable;
let binding;
if (isStandaloneBun) {
  // Catching the require lets Bun compile apps that bundle this grammar without loading it or supplying a prebuild.
  try {
    // oxlint-disable-next-line unicorn/prefer-module -- Bun embeds the relative native addon through require.
    binding = require(`../../prebuilds/${process.platform}-${process.arch}/tree-sitter-KEBAB_PARSER_NAME.node`);
  } catch (error) {
    throw new Error(`Failed to load the grammar's native prebuild: ${String(error)}`, { cause: error });
  }
} else {
  const { default: loadBinding } = await import("node-gyp-build");
  binding = loadBinding(root);
}

try {
  if (isStandaloneBun) {
    // oxlint-disable-next-line unicorn/prefer-module -- Bun embeds the relative metadata through require.
    binding.nodeTypeInfo = require("../../src/node-types.json");
  } else {
    const { default: nodeTypes } = await import(`${root}/src/node-types.json`, { with: { type: "json" } });
    binding.nodeTypeInfo = nodeTypes;
  }
} catch {}

export default binding;

import assert from 'node:assert/strict';
import fs from 'node:fs/promises';

import { parseSync } from 'rolldown/utils';

const [runtime, declarations] = await Promise.all([parseDsl('dsl.js'), parseDsl('dsl.d.ts')]);
const runtimeNames = runtime.flatMap(({ expression }) => {
  if (expression?.type !== 'AssignmentExpression' || expression.operator !== '=') return [];
  const { left } = expression;
  return left.type === 'MemberExpression' && left.object.name === 'globalThis' && !left.computed
    ? [left.property.name]
    : [];
});
const dsl = declarations.find(
  ({ declaration }) => declaration?.type === 'TSInterfaceDeclaration' && declaration.id.name === 'DSL'
)?.declaration;
assert.ok(dsl, 'The public DSL interface is missing.');
const declarationNames = dsl.body.body.map(({ key, computed }) => {
  assert.ok(
    !computed && (key?.type === 'Identifier' || typeof key?.value === 'string'),
    'DSL globals must have named declaration members.'
  );
  return key.name ?? key.value;
});
assert.deepEqual(
  new Set(runtimeNames),
  new Set(declarationNames),
  'The DSL declarations must match the globals injected by the CLI.'
);

async function parseDsl(file) {
  const source = await fs.readFile(new URL(`../../../crates/generate/src/${file}`, import.meta.url), 'utf8');
  const { program, errors } = parseSync(file, source);
  assert.deepEqual(errors, []);
  return program.body;
}

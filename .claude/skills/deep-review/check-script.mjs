// Syntax check of deep-review.js without a run. `node --check` rejects every Workflow script: the
// runtime runs the body inside an async function, where top-level `await` and `return` are legal.
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { Script } from 'node:vm'

const path = process.argv[2] ?? fileURLToPath(new URL('deep-review.js', import.meta.url))
const source = readFileSync(path, 'utf8')
if (!/^export const meta = \{/m.test(source)) {
  console.error(`${path}: no \`export const meta = {\` line`)
  process.exit(1)
}
// The wrapper opens on the first line, so a syntax error reports the file's own line number.
const body = source.replace(/^export const meta/m, 'const meta')
new Script(`(async () => {${body}\n})`, { filename: path }) // compiles, never runs
console.log(`${path}: ok`)

// react-docgen-typescript on one corpus (scripts/weekly.py): every component's props with their declaring file, plus
// RDT's own wall time and peak RSS. RDT comes from apps/oracle, with the options its harness uses.
//
// Usage: node scripts/rdt.mjs <file-list> <tsconfig> <out.json>
import { readFileSync, writeFileSync } from 'node:fs'
import { createRequire, registerHooks } from 'node:module'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { isReactTypes } from '../apps/oracle/src/path-class.ts'

const oracle = fileURLToPath(new URL('../apps/oracle/package.json', import.meta.url))
// RDT 2.4.0 calls TypeScript's in-process compiler API, which TypeScript 7 does not ship (its `typescript` export is the
// version alone), and pnpm resolves RDT's `typescript` peer to apps/oracle's 7.1. So RDT, and nothing else, gets the
// `typescript-6` alias apps/oracle keeps for it.
registerHooks({
  resolve(specifier, context, next) {
    const fromRdt = specifier === 'typescript' && context.parentURL?.includes('/react-docgen-typescript/')
    return fromRdt
      ? next('typescript-6', { ...context, parentURL: pathToFileURL(oracle).href })
      : next(specifier, context)
  },
})
const require = createRequire(oracle)
const { withCustomConfig } = require('react-docgen-typescript')

const [listFile, tsconfig, out] = process.argv.slice(2)
if (!out) {
  console.error('usage: node scripts/rdt.mjs <file-list> <tsconfig> <out.json>')
  process.exit(2)
}
const files = readFileSync(listFile, 'utf8').split('\n').filter(Boolean)
const start = performance.now()
const parser = withCustomConfig(tsconfig, {
  shouldExtractLiteralValuesFromEnum: true,
  shouldRemoveUndefinedFromOptional: true,
  propFilter: { skipPropsWithoutDoc: false },
})
const docs = parser.parse(files)
const wallMs = performance.now() - start
// `type` stays RDT's type name, which is the string "enum" for a literal union. The oracle (apps/oracle/src/tool-norm.ts)
// needs the whole type object (`raw`, and the literal `value` list), kept for a component's own props: React's inherited
// ones, about nine in ten of the total, are not compared.
const components = docs.map((d) => ({
  file: d.filePath,
  name: d.displayName,
  props: Object.fromEntries(
    Object.entries(d.props ?? {}).map(([k, p]) => {
      const parent = p.parent?.fileName ?? p.declarations?.[0]?.fileName ?? ''
      const own = !isReactTypes(parent)
      return [
        k,
        { required: Boolean(p.required), type: p.type?.name ?? '', parent, ...(own && { typeObject: p.type }) },
      ]
    }),
  ),
}))
// `maxRSS` is in kilobytes on every platform Node supports.
const peakRssMiB = process.resourceUsage().maxRSS / 1024
writeFileSync(out, JSON.stringify({ wallMs, peakRssMiB, components }))
console.error(`dumped ${components.length} components in ${(wallMs / 1000).toFixed(1)} s, ${peakRssMiB.toFixed(0)} MiB`)

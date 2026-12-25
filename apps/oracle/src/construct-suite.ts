// The deterministic construct suite's pure half (apps/oracle/construct-suite/README.md): which fixtures exist, the verdict
// one of Caliper's props earns against its golden, and the check of the expectations file. Nothing here runs the checker
// or Caliper, so tests/construct-suite.test.ts can pin it without either.
import { existsSync, readdirSync, readFileSync, realpathSync } from 'node:fs'
import { join, relative } from 'node:path'
import { caliperNorm } from './caliper-norm.ts'
import { pathOfExport, exportPathKey, type ComponentExport } from './component-join.ts'
import type { PropType } from '../../../packages/napi/index.d.ts'
import { compare, type Norm } from './oracle-compare.ts'
import { isAgreement, ROW_VERDICTS, type RowVerdict } from './vocabulary.ts'

/** The prop every fixture states its type through, unless it names another in a `// prop: <name>` comment: a row about
 * a prop its component does not choose the name of (a context Provider's `value`, an attribute such as `className`). */
export const PROP = 'p'

const PROP_COMMENT = /^\/\/ prop: (\S+)$/m

/** The prop a fixture's row is about. */
export function propOf(source: string): string {
  return PROP_COMMENT.exec(source)?.[1] ?? PROP
}

/** What `--check` and the test read back from `<name>.golden.json`. */
export interface Golden {
  /** The checker's type of prop `p`, normalized by src/oracle-checker.ts. */
  checker: Norm
  /** `checker.typeToString` of the same type, for the reader of a diff. */
  text: string
  /** What else the checker states about prop `p`, compared on every row in both lanes (`factDifferences`). */
  facts: Facts
}

/** The facts about a prop besides its type that both lanes are held to, as the checker (and its AST) states them. */
export interface Facts {
  /** `getDocumentationComment`. */
  description: string
  /** `getJsDocTags`, by name, the last of a repeated tag winning, each text trimmed. */
  tags: Record<string, string>
  /** The default the component's code gives it, as written (a destructured parameter's initializer, else `defaultProps`),
   * which wins as in react-docgen-typescript; else the text of its `@default` (or `@defaultValue`) tag; else null. */
  default: string | null
  required: boolean
  /** react-docgen-typescript's `parent`: the interface its first declaration is a member of, by name and by file
   * relative to the suite (pnpm store versions redacted to `[VERSION]`); null for a member of a type literal. */
  parent: { name: string; file: string } | null
  /** The members of the union its declaration writes, in written order (through a non-generic alias it names), each
   * normalized as `checker` is; null when it writes no union. */
  order: Norm[] | null
}

export type FactName = keyof Facts

export const FACTS: FactName[] = ['description', 'tags', 'default', 'required', 'parent', 'order']

/** One row: a component of a fixture file. A file holds one row (`Row`, exported as `Row`) unless it lists its
 * components (`componentsOf`). */
export interface Fixture {
  /** `<family>/<NN>-<slug>`, or `<family>/<NN>-<slug>#<component>` in a file of several components: the row id the
   * expectations file keys on. */
  id: string
  /** The fixture's absolute path. */
  file: string
  /** The golden's absolute path, next to the fixture: `<NN>-<slug>.golden.json`, or `<NN>-<slug>.<component>.golden.json`. */
  golden: string
  /** The component's display name in Caliper's output. */
  component: string
  /** How the module exports it: the export name (`default` for the default export), then the properties of the export
   * a sub-component is attached to (`['default', 'Item']` for `Menu.Item = Item; export default Menu`). */
  exportPath: string[]
  /** The prop the row compares: `p`, or the one a `// prop:` comment names. */
  prop: string
}

const FIXTURE = /^\d{2}-[a-z0-9][a-z0-9-]*\.tsx$/
const COMPONENTS = /^\/\/ components:(.*)$/m

/** A fixture of several components lists them in a comment, each as `<display name>=<export path>`:
 * `// components: Item=default.Item Menu=default`. Undefined for a fixture of one `Row`. */
export function componentsOf(source: string): { component: string; exportPath: string[] }[] | undefined {
  const line = COMPONENTS.exec(source)?.[1]
  if (line === undefined) return undefined
  return line
    .trim()
    .split(/\s+/)
    .map((entry) => {
      const [component, path] = entry.split('=')
      if (!component || !path) throw new Error(`"${entry}": a listed component is <display name>=<export path>`)
      return { component, exportPath: path.split('.') }
    })
}

/** Every row of every `<family>/<NN>-<slug>.tsx` under `dir`, sorted by id. A `.tsx` whose name breaks the pattern is
 * an error, not a row that quietly never runs. */
export function listFixtures(dir: string): Fixture[] {
  const fixtures: Fixture[] = []
  for (const family of readdirSync(dir, { withFileTypes: true })) {
    if (!family.isDirectory()) continue
    for (const entry of readdirSync(join(dir, family.name))) {
      if (!entry.endsWith('.tsx')) continue
      if (!FIXTURE.test(entry)) {
        throw new Error(`${family.name}/${entry}: a fixture is named <NN>-<slug>.tsx (lowercase)`)
      }
      const file = join(dir, family.name, entry)
      const id = `${family.name}/${entry.replace(/\.tsx$/, '')}`
      const source = readFileSync(file, 'utf8')
      const prop = propOf(source)
      const listed = componentsOf(source)
      if (listed === undefined) {
        fixtures.push({
          id,
          file,
          golden: file.replace(/\.tsx$/, '.golden.json'),
          component: 'Row',
          exportPath: ['Row'],
          prop,
        })
        continue
      }
      for (const { component, exportPath } of listed) {
        fixtures.push({
          id: `${id}#${component}`,
          file,
          golden: file.replace(/\.tsx$/, `.${component}.golden.json`),
          component,
          exportPath,
          prop,
        })
      }
    }
  }
  return fixtures.toSorted((a, b) => (a.id < b.id ? -1 : 1))
}

/** Where Caliper's component for a row is, keyed by `rowKey`: the file and the way its module exports it, the same on
 * both sides, never the display name that two components of a file can share. */
export const rowKey = (file: string, exportedAs: readonly string[]): string => exportPathKey(file, exportedAs)

/** The `rowKey` of each way the module exports one of Caliper's components. */
export function rowKeysOf(component: { filePath: string; exports: ComponentExport[] }): string[] {
  const file = realpathSync(component.filePath)
  return component.exports.map((e) => rowKey(file, pathOfExport(e)))
}

/** The verdict for Caliper's prop against the golden. A prop with `degradedBy` that is only `less precise` is an
 * `opaque with marker`: Caliper said it did not evaluate the type. A `wrong` prop stays wrong with or without a marker. */
export function rowVerdict(prop: { type: PropType; degradedBy?: unknown } | undefined, golden: Golden): RowVerdict {
  if (prop === undefined) return 'missing'
  const verdict = compare(caliperNorm(prop.type), golden.checker)
  const marked = Array.isArray(prop.degradedBy) && prop.degradedBy.length > 0
  return marked && verdict === 'less precise' ? 'opaque with marker' : verdict
}

/** The facts of Caliper's prop that differ from the golden's, in `FACTS` order. A prop Caliper did not list has no
 * facts to compare (its verdict is `missing`). `suite` is the suite's real path, which a golden's `parent.file` is
 * relative to. A union's order differs when two of Caliper's members that each state one written member stand in the
 * other order; members it does not state one for are the type verdict's business. */
export function factDifferences(prop: any | undefined, golden: Golden, suite: string): FactName[] {
  if (prop === undefined) return []
  const { facts } = golden
  const caliperParent = prop.parent
    ? { name: prop.parent.name, file: redactPnpmVersions(relative(suite, onDisk(prop.parent.fileName))) }
    : null
  const same: Record<FactName, boolean> = {
    description: (prop.description ?? '') === facts.description,
    tags: sameRecord(prop.tags ?? {}, facts.tags),
    default: (prop.defaultValue?.value ?? null) === facts.default,
    required: prop.required === facts.required,
    parent: JSON.stringify(caliperParent) === JSON.stringify(facts.parent),
    order: facts.order === null || keepsOrder(prop.type, facts.order),
  }
  return FACTS.filter((fact) => !same[fact])
}

/** Replace pnpm store versions (`.pnpm/@types+react@19.3.4/`) with `[VERSION]`, so dependency bumps don't rewrite
 * goldens that reference a package under `node_modules/.pnpm`. The version starts at the first `@` after index 0 of
 * the segment, keeping a scope's leading `@` and redacting peer suffixes (`react-dom@19.3.0_react@19.3.0`) whole. */
export function redactPnpmVersions(path: string): string {
  return path.replaceAll(/(\.pnpm\/[^/][^/@]*)@[^/]+/g, '$1@[VERSION]')
}

/** The real path of a file that exists; any other path as it is, so it differs from the golden's instead of throwing. */
const onDisk = (file: string): string => (existsSync(file) ? realpathSync(file) : file)

function sameRecord(a: Record<string, string>, b: Record<string, string>): boolean {
  const keys = Object.keys(a).toSorted()
  return JSON.stringify(keys) === JSON.stringify(Object.keys(b).toSorted()) && keys.every((key) => a[key] === b[key])
}

/** Whether Caliper's union states the written members it has in their written order. A member of Caliper's states one
 * written member: in `Element | React.JSX.Element`, the DOM's `Element` and React's `JSX.Element` both agree with
 * Caliper's `Element` by name (the checker side names both `Element`), and the second goes to the next that agrees. */
function keepsOrder(type: any, written: Norm[]): boolean {
  if (type?.kind !== 'union' || !Array.isArray(type.members)) return true
  const members = type.members.map((member: any) => caliperNorm(member))
  const used = new Set<number>()
  const positions = written
    .map((member) => {
      const position = members.findIndex(
        (mine: Norm, index: number) => !used.has(index) && isAgreement(compare(mine, member)),
      )
      used.add(position)
      return position
    })
    .filter((position) => position >= 0)
  return positions.every((position, index) => index === 0 || position > positions[index - 1]!)
}

export interface Expectation {
  /** The verdicts the row may have; the test fails on any other. */
  verdicts: RowVerdict[]
  /** Why Caliper falls short of the checker here. Present exactly on a documented gap. */
  gap?: string
  /** The facts (`factDifferences`) Caliper may state differently from the golden, each with the reason. The test fails
   * on any other difference, and on a listed fact that no longer differs. */
  facts?: Partial<Record<FactName, string>>
  /** checker-expectations.json only: why the checker path's answer is accepted although its verdict ranks below the
   * structural path's for the same row (see `againstStructural` in src/construct-checker-run.ts). */
  improvement?: string
  /** checker-expectations.json only: the row's answer differs with the structural fallback off (ADR 0026, S7), as
   * `fallbackCause` in src/construct-checker-run.ts states it. Only a checker limit may be listed: a cause `checker could
   * not read: <kinds>`, whose answer with the fallback off is typed (`opaque`, with `degradedBy`), with `limit` saying
   * why the checker cannot do better. Any other dependence on the fallback fails the lane, listed or not. */
  fallback?: string
  /** checker-expectations.json only, with `fallback`: why the type is a genuine limit and not a gap in Caliper. */
  limit?: string
}

/** The cause prefix of the one kind of `fallback` entry the lane accepts: a type the checker leaves unread. */
export const CHECKER_LIMIT = 'checker could not read: '

/** Problems with the expectations against the fixtures; empty when they agree. */
export function expectationProblems(ids: string[], rows: Record<string, Expectation>): string[] {
  const problems: string[] = []
  for (const id of ids) {
    const row = rows[id]
    if (row === undefined) {
      problems.push(`${id}: no entry in expectations.json`)
      continue
    }
    if (!Array.isArray(row.verdicts) || row.verdicts.length === 0) {
      problems.push(`${id}: "verdicts" must list at least one verdict`)
      continue
    }
    const unknown = row.verdicts.filter((v) => !ROW_VERDICTS.includes(v))
    if (unknown.length > 0) problems.push(`${id}: unknown verdict ${unknown.join(', ')}`)
    const green = row.verdicts.every((v) => isAgreement(v))
    const anyGreen = row.verdicts.some((v) => isAgreement(v))
    if (green && row.gap !== undefined) problems.push(`${id}: a green row carries no "gap"`)
    if (!green && anyGreen) {
      problems.push(`${id}: a gap must not allow identical or spelled, or an improvement goes unnoticed`)
    }
    if (!anyGreen && (typeof row.gap !== 'string' || row.gap.trim() === '')) {
      problems.push(`${id}: a row that is not identical or spelled is a documented gap and needs a "gap" reason`)
    }
    if (row.fallback !== undefined && (typeof row.fallback !== 'string' || !row.fallback.startsWith(CHECKER_LIMIT))) {
      problems.push(`${id}: "fallback" may only list a checker limit ("${CHECKER_LIMIT}<kinds>"); fix the row instead`)
    }
    if ((row.fallback === undefined) !== (row.limit === undefined)) {
      problems.push(`${id}: "fallback" and "limit" go together: a listed checker limit says why it is one`)
    } else if (row.limit !== undefined && (typeof row.limit !== 'string' || row.limit.trim() === '')) {
      problems.push(`${id}: "limit" needs a reason`)
    }
    for (const [fact, reason] of Object.entries(row.facts ?? {})) {
      if (!FACTS.includes(fact as FactName)) problems.push(`${id}: unknown fact ${fact}`)
      if (typeof reason !== 'string' || reason.trim() === '') problems.push(`${id}: the fact ${fact} needs a reason`)
    }
  }
  const known = new Set(ids)
  for (const id of Object.keys(rows)) if (!known.has(id)) problems.push(`${id}: expectation without a fixture`)
  return problems
}

/** What is wrong with a row's facts against its expectation: a fact that differs and is not listed (a regression), and
 * a listed fact that no longer differs (update the expectation). Empty when they agree. */
export function factFailures(id: string, differing: FactName[], row: Expectation): string[] {
  const listed = Object.keys(row.facts ?? {}) as FactName[]
  return [
    ...differing
      .filter((fact) => !listed.includes(fact))
      .map((fact) => `${id}: ${fact} differs from the golden (a regression, or list it under "facts" with the reason)`),
    ...listed
      .filter((fact) => !differing.includes(fact))
      .map((fact) => `${id}: ${fact} no longer differs from the golden: remove it from "facts"`),
  ]
}

const rank = (v: RowVerdict) => ROW_VERDICTS.indexOf(v)

/** Null when `verdict` is allowed; otherwise what moved, for the failure message. */
export function expectationFailure(id: string, verdict: RowVerdict, row: Expectation): string | null {
  if (row.verdicts.includes(verdict)) return null
  const here = rank(verdict)
  let direction = 'unexpected'
  if (here < Math.min(...row.verdicts.map(rank))) direction = 'better than expected: update expectations.json'
  else if (here > Math.max(...row.verdicts.map(rank))) direction = 'worse than expected: a regression'
  return `${id}: ${verdict} (${direction}; allowed ${row.verdicts.join(' | ')})`
}

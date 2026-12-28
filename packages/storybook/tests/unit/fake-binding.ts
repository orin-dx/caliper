import type {
  ComponentEntry,
  Diagnostic,
  ExtractionOutput,
  IncrementalUpdate,
  RdtComponentDoc,
  WireDiagnostic,
} from 'caliper-docgen-napi'
import { SUPPORTED_SCHEMA_VERSION } from '../../src/schema.js'
import type { SessionBinding } from '../../src/session.js'

/** A component of a module that exports it under its own name, unless `exportedAs` says how (`default`, `Menu.Item`). */
export function entry(displayName: string, filePath: string, exportedAs?: string[]): ComponentEntry {
  const exports = exportedAs?.map((path) => {
    const [name, ...members] = path.split('.')
    return { name, members }
  }) ?? [{ name: displayName, members: [] }]
  return {
    displayName,
    filePath,
    description: '',
    props: {},
    inheritance: [],
    notableInherited: {},
    discriminantProp: null,
    composes: [],
    tags: {},
    methods: [],
    detectedBy: 'functionDeclaration',
    exported: exports.length > 0,
    exports,
  }
}

export function rdtDoc(displayName: string, propNames: string[] = []): RdtComponentDoc {
  return {
    displayName,
    description: `${displayName} docs.`,
    props: Object.fromEntries(
      propNames.map((name) => [
        name,
        { name, type: { name: 'string' }, required: false, defaultValue: null, description: '', parent: null },
      ]),
    ),
    methods: [],
    tags: {},
    composes: [],
  }
}

export function warning(affects: string[], severity: Diagnostic['severity'] = 'warning'): Diagnostic {
  return {
    severity,
    message: 'Cannot resolve type',
    file: null,
    line: null,
    column: null,
    help: null,
    code: 'x',
    affects,
  }
}

type WithDiagnostics<T> = Omit<T, 'diagnostics' | 'removedDiagnostics'> & {
  diagnostics?: Diagnostic[]
  removedDiagnostics?: Diagnostic[]
}

/** Writes `diagnostics` as the binding does: each `affects` list is an entry of `lists`, under an id. */
function wire(diagnostics: Diagnostic[] = [], lists: Record<string, string[]>): WireDiagnostic[] {
  return diagnostics.map(({ affects, ...rest }) => {
    if (!affects?.length) return rest
    const id = affects.join('|')
    lists[id] = affects
    return { ...rest, affects: id }
  })
}

/** A stand-in for the native binding: a fixed cold index, then one queued update per look at the files. */
export class FakeBinding implements SessionBinding {
  /** How many times the files were looked at. */
  looks = 0
  /** The updates the next looks return, in order; a look with none queued finds nothing changed. */
  readonly updates: Partial<WithDiagnostics<IncrementalUpdate>>[] = []
  docs: Record<string, RdtComponentDoc> = {}
  /** Runs while a look is under way, before its update is returned. */
  duringLook: (() => void) | undefined
  initializations = 0
  closed = false
  private revision = 1

  constructor(public output: Partial<WithDiagnostics<ExtractionOutput>>) {}

  createSession = (): number => 7

  initializeSessionIndex = async (): Promise<string> => {
    this.initializations++
    const nameLists: Record<string, string[]> = {}
    const { diagnostics, ...rest } = this.output
    return JSON.stringify({
      schemaVersion: SUPPORTED_SCHEMA_VERSION,
      components: {},
      nameLists,
      diagnostics: wire(diagnostics, nameLists),
      ...rest,
    })
  }

  ensureFresh = async (): Promise<string> => {
    this.looks++
    const during = this.duringLook
    this.duringLook = undefined
    during?.()
    await Promise.resolve()
    const next = this.updates.shift()
    const nameLists: Record<string, string[]> = {}
    const { diagnostics, removedDiagnostics, ...rest } = next ?? {}
    const update: IncrementalUpdate = {
      schemaVersion: SUPPORTED_SCHEMA_VERSION,
      revision: next ? ++this.revision : this.revision,
      updatedComponents: [],
      props: {},
      propSets: {},
      updatedKeys: [],
      removedKeys: [],
      affectedFiles: [],
      durationMs: 0,
      ...rest,
      removedDiagnostics: wire(removedDiagnostics, nameLists),
      diagnostics: wire(diagnostics, nameLists),
      nameLists,
    }
    return JSON.stringify(update)
  }

  sessionDocgenInfo = async (_sessionId: number, keys: string[]): Promise<string> =>
    JSON.stringify(
      Object.fromEntries(keys.filter((key) => Object.hasOwn(this.docs, key)).map((key) => [key, this.docs[key]])),
    )

  /** Counts the components a lazy session was asked to resolve. */
  resolved: string[] = []
  /** The keys passed to each `sessionComponentAnswers` call, in order. */
  answerCalls: string[][] = []

  /** The keys whose answer the binding says awaits the checker. */
  readonly pending = new Set<string>()
  /** An answer's own diagnostics, where they differ from the index's (a checker answer superseded some). */
  readonly answerDiagnostics: Record<string, Diagnostic[]> = {}

  /** The binding's answers: it decides each one's diagnostics and whether it awaits the checker. */
  sessionComponentAnswers = async (_sessionId: number, keys: string[]): Promise<string> => {
    this.answerCalls.push([...keys])
    this.resolved.push(...keys)
    const diagnostics = this.output.diagnostics ?? []
    return JSON.stringify(
      Object.fromEntries(
        keys
          .filter((key) => Object.hasOwn(this.docs, key))
          .map((key) => [
            key,
            {
              docgenInfo: this.docs[key],
              diagnostics: this.answerDiagnostics[key] ?? diagnostics.filter((each) => each.affects?.includes(key)),
              awaitsChecker: this.pending.has(key),
              revision: this.revision,
            },
          ]),
      ),
    )
  }

  /** The keys of each background prefetch, in order. */
  prefetched: string[][] = []

  sessionPrefetch = async (_sessionId: number, keys: string[]): Promise<number> => {
    this.prefetched.push(keys)
    return keys.length
  }

  /** The keys of each cancel, in order. */
  cancelled: string[][] = []

  sessionCancel = (_sessionId: number, keys: string[]): void => {
    this.cancelled.push(keys)
  }

  /** The keys of each wait for the checker; the wait resolves with `settled`. */
  settles: string[][] = []
  settled: Promise<boolean> = Promise.resolve(true)

  sessionCheckerSettled = async (_sessionId: number, keys: string[]): Promise<boolean> => {
    this.settles.push(keys)
    return this.settled
  }

  closeSession = (): void => {
    this.closed = true
  }
}

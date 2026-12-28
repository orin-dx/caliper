import type {
  ComponentEntry,
  ComponentExport,
  ExtractionOutput,
  IncrementalUpdate,
  RdtComponentDoc,
} from 'caliper-docgen-napi'
import type { EnvironmentModuleNode } from 'vite'
import { canonicalPath, normalizePath } from './paths.js'

const IDENTIFIER = /^[A-Za-z_$][\w$]*$/
const FORBIDDEN_MEMBERS = new Set(['__proto__', 'prototype', 'constructor'])
const ESCAPE_JSON_FOR_JS: Record<string, string> = {
  '<': String.raw`\u003c`,
  '>': String.raw`\u003e`,
  '\u2028': String.raw`\u2028`,
  '\u2029': String.raw`\u2029`,
}

/** Emits a JS string literal that cannot break out of an inline `<script>` tag or legacy JS line terminator. */
function escapeJsString(value: string): string {
  return JSON.stringify(value).replaceAll(/[<>\u2028\u2029]/g, (ch) => ESCAPE_JSON_FOR_JS[ch]!)
}

/**
 * Emits a JS expression that parses `json` without losing own `"__proto__"` properties or breaking out of an inline
 * `<script>` tag.
 */
export function jsonExpression(json: string): string {
  return `JSON.parse(${escapeJsString(json)})`
}

interface IndexedComponent {
  filePath: string
  exports: readonly ComponentExport[]
}

/** Which file declares each output key and how it exports it, kept in step with the session for `injectDocgenInfo`. */
export class ComponentFiles {
  private readonly entries = new Map<string, IndexedComponent>()
  private readonly byFile = new Map<string, Set<string>>()

  private setEntry(key: string, entry: Pick<ComponentEntry, 'filePath' | 'exports'>): void {
    const prev = this.entries.get(key)
    const filePath = canonicalPath(entry.filePath)
    if (prev && prev.filePath !== filePath) {
      const prevKeys = this.byFile.get(prev.filePath)
      if (prevKeys) {
        prevKeys.delete(key)
        if (prevKeys.size === 0) this.byFile.delete(prev.filePath)
      }
    }
    this.entries.set(key, { filePath, exports: entry.exports ?? [] })
    let keys = this.byFile.get(filePath)
    if (!keys) {
      keys = new Set()
      this.byFile.set(filePath, keys)
    }
    keys.add(key)
  }

  private deleteEntry(key: string): void {
    const prev = this.entries.get(key)
    if (!prev) return
    this.entries.delete(key)
    const prevKeys = this.byFile.get(prev.filePath)
    if (prevKeys) {
      prevKeys.delete(key)
      if (prevKeys.size === 0) this.byFile.delete(prev.filePath)
    }
  }

  index(output: ExtractionOutput): void {
    this.entries.clear()
    this.byFile.clear()
    for (const [key, entry] of Object.entries(output.components)) {
      this.setEntry(key, entry)
    }
  }

  apply(update: IncrementalUpdate): void {
    for (const key of update.removedKeys) this.deleteEntry(key)
    update.updatedKeys.forEach((key, i) => {
      const entry = update.updatedComponents[i]
      if (entry) this.setEntry(key, entry)
    })
  }

  keysIn(file: string): string[] {
    const keys = this.byFile.get(canonicalPath(file))
    return keys ? [...keys] : []
  }

  exportsOf(key: string): readonly ComponentExport[] {
    return this.entries.get(key)?.exports ?? []
  }
}

interface AstNode {
  type: string
  name?: unknown
  value?: unknown
  id?: AstNode | null
  source?: unknown
  declaration?: AstNode | null
  declarations?: readonly AstNode[]
  specifiers?: ReadonlyArray<{ local?: AstNode; exported?: AstNode }>
  properties?: readonly AstNode[]
  elements?: ReadonlyArray<AstNode | null>
  left?: AstNode
  argument?: AstNode
}

function asNode(value: unknown): AstNode | undefined {
  return value && typeof value === 'object' && typeof (value as { type?: unknown }).type === 'string'
    ? (value as AstNode)
    : undefined
}

function collectPatternNames(pattern: AstNode | null | undefined, names: string[]): void {
  if (!pattern) return
  if (pattern.type === 'Identifier') {
    if (typeof pattern.name === 'string') names.push(pattern.name)
  } else if (pattern.type === 'ObjectPattern') {
    for (const prop of pattern.properties ?? []) {
      collectPatternNames(prop.type === 'RestElement' ? prop.argument : asNode(prop.value), names)
    }
  } else if (pattern.type === 'ArrayPattern') {
    for (const el of pattern.elements ?? []) collectPatternNames(el, names)
  } else if (pattern.type === 'AssignmentPattern') {
    collectPatternNames(pattern.left, names)
  } else if (pattern.type === 'RestElement') {
    collectPatternNames(pattern.argument, names)
  }
}

function exportNameOf(node: AstNode | undefined): string | undefined {
  if (!node) return undefined
  if (node.type === 'Identifier' && typeof node.name === 'string') return node.name
  if (node.type === 'Literal' && typeof node.value === 'string') return node.value
  return undefined
}

/** Maps each local export name in a parsed JS module (`default` for the default export) to its lexical binding name. */
export function extractExportBindings(program: { body?: readonly unknown[] }): Map<string, string> {
  const bindings = new Map<string, string>()
  for (const rawStmt of program.body ?? []) {
    const stmt = asNode(rawStmt)
    if (!stmt) continue
    if (stmt.type === 'ExportNamedDeclaration' && !stmt.source) {
      const decl = asNode(stmt.declaration)
      if (decl?.type === 'FunctionDeclaration' || decl?.type === 'ClassDeclaration') {
        if (typeof decl.id?.name === 'string') bindings.set(decl.id.name, decl.id.name)
      } else if (decl?.type === 'VariableDeclaration') {
        const names: string[] = []
        for (const declarator of decl.declarations ?? []) collectPatternNames(asNode(declarator.id), names)
        for (const name of names) bindings.set(name, name)
      }
      for (const spec of stmt.specifiers ?? []) {
        const local =
          spec.local?.type === 'Identifier' && typeof spec.local.name === 'string' ? spec.local.name : undefined
        const exported = exportNameOf(spec.exported)
        if (local && exported) bindings.set(exported, local)
      }
    } else if (stmt.type === 'ExportDefaultDeclaration') {
      const decl = asNode(stmt.declaration)
      if (decl?.type === 'Identifier' && typeof decl.name === 'string') {
        bindings.set('default', decl.name)
      } else if (
        (decl?.type === 'FunctionDeclaration' || decl?.type === 'ClassDeclaration') &&
        typeof decl.id?.name === 'string'
      ) {
        bindings.set('default', decl.id.name)
      }
    }
  }
  return bindings
}

/** Resolves a component's runtime JS target expression from its module exports and lexical export bindings. */
export function resolveDocgenTarget(
  exports: readonly ComponentExport[],
  bindings: ReadonlyMap<string, string>,
): string | undefined {
  for (const { name, members } of exports) {
    const local = bindings.get(name)
    if (!local || !IDENTIFIER.test(local)) continue
    if (members.some((member) => FORBIDDEN_MEMBERS.has(member))) continue
    const suffix = members
      .map((member) => (IDENTIFIER.test(member) ? `.${member}` : `[${escapeJsString(member)}]`))
      .join('')
    return `${local}${suffix}`
  }
  return undefined
}

/** One `__docgenInfo` assignment per component whose export resolves to a lexical binding in the module. */
export function docgenAssignments(
  docs: Record<string, RdtComponentDoc>,
  exportsByKey: ReadonlyMap<string, readonly ComponentExport[]>,
  bindings: ReadonlyMap<string, string>,
): string | undefined {
  const lines: string[] = []
  for (const [key, doc] of Object.entries(docs)) {
    const target = resolveDocgenTarget(exportsByKey.get(key) ?? [], bindings)
    if (!target) continue
    lines.push(`try { ${target}.__docgenInfo = ${jsonExpression(JSON.stringify(doc))} } catch {}`)
  }
  return lines.length > 0 ? lines.join('\n') : undefined
}

interface ModuleGraph {
  getModulesByFile(file: string): Set<EnvironmentModuleNode> | undefined
  invalidateModule(mod: EnvironmentModuleNode): void
}

/** Invalidates and returns the modules declaring components `update` changed, other than `changedFile`'s own. */
export function invalidateDeclaringModules(
  moduleGraph: ModuleGraph,
  update: IncrementalUpdate,
  changedFile: string,
): EnvironmentModuleNode[] {
  const changed = canonicalPath(changedFile)
  const seen = new Set<EnvironmentModuleNode>()
  const modules: EnvironmentModuleNode[] = []
  for (const entry of update.updatedComponents) {
    const canonical = canonicalPath(entry.filePath)
    if (canonical === changed) continue
    const candidates = new Set([canonical, normalizePath(entry.filePath)])
    for (const candidate of candidates) {
      for (const mod of moduleGraph.getModulesByFile(candidate) ?? []) {
        if (seen.has(mod)) continue
        seen.add(mod)
        moduleGraph.invalidateModule(mod)
        modules.push(mod)
      }
    }
  }
  return modules
}

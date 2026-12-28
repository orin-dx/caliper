// Reading a story file the way Storybook's meta-component resolver does, for the docgen provider.

import { createMetaComponentResolver } from 'storybook/internal/common'
import { type CsfFile, loadCsf } from 'storybook/internal/csf-tools'
import { canonicalPath } from './lookups.js'
import type { Documentation, DocgenSession } from './session.js'

export interface StoryFile {
  csf: CsfFile
  storyPath: string
  importPath: string
}

export interface LocatedComponent {
  key: string
  path: string
}

/** Resolves a story's `meta.component` (or a `Namespace.Member` expression) to its session key and canonical path. */
export function createComponentLocator(): (
  session: DocgenSession,
  target: CsfFile,
  storyPath: string,
) => LocatedComponent {
  const metaComponent = createMetaComponentResolver()
  const resolveMeta = (csf: CsfFile, storyPath: string) => {
    try {
      return metaComponent(csf, storyPath)
    } catch (error) {
      throw new ResolverFailureError((error as Error).message)
    }
  }

  function memberComponent(session: DocgenSession, csf: CsfFile, storyPath: string): LocatedComponent | undefined {
    const node = csf._metaAnnotations.component as
      | {
          type?: string
          computed?: boolean
          object?: { type?: string; name?: string }
          property?: { type?: string; name?: string }
        }
      | undefined
    if (node?.type !== 'MemberExpression' || node.computed) return undefined
    if (node.object?.type !== 'Identifier' || !node.object.name || !node.property?.name) return undefined
    const owner = resolveMeta(storyFor(csf, storyPath, node.object.name), storyPath)
    if (!('component' in owner) || !owner.component.path) return undefined
    const { path: rawPath, exportName, localName } = owner.component
    const path = canonicalPath(rawPath)
    const key = session.keyOfMember({ exportName, localName }, node.property.name, path)
    return key ? { key, path } : undefined
  }

  return (session, target, storyPath) => {
    const resolution = resolveMeta(target, storyPath)
    if ('component' in resolution) {
      const { path: rawPath, exportName, localName } = resolution.component
      if (!rawPath) throw new Error(`no file for the import of ${exportName}`)
      const path = canonicalPath(rawPath)
      const key = session.resolveExport(path, exportName, localName)
      if (key) return { key, path }
      const member = memberComponent(session, target, storyPath)
      if (member) return member
      throw new Error(noComponent(session, exportName, path))
    }
    const member = memberComponent(session, target, storyPath)
    if (member) return member
    throw new Error(`meta.component: ${resolution.reason}`)
  }
}

/**
 * `csf`'s story file as the resolver reads it, with `meta.component` being `expression`. The file is parsed again with
 * the expression appended as a statement, so every node has source text for the resolver to report an expression it
 * cannot follow, and every statement stays: the resolver follows the story's imports and local bindings
 * (`const parts = { Item }`) as it does for the written meta, whichever form the meta takes (`export default`,
 * `export { meta as default }`, a CSF factory's `preview.meta()`).
 */
export function storyFor(csf: CsfFile, storyPath: string, expression: string): CsfFile {
  const code = `${csf.editor.toString()}\n;(${expression})\n`
  const parsed = loadCsf(code, { fileName: storyPath, makeTitle: () => 'caliper-docgen' }).parse()
  const statement = parsed.program.body.at(-1)
  if (statement?.type !== 'ExpressionStatement') throw new Error(`no expression to resolve for ${expression}`)
  // The parsed file stands in for the written one, with only its component swapped.
  return Object.create(parsed, { _metaAnnotations: { value: { component: statement.expression } } })
}

/** The resolver threw instead of answering: a defect to hand to the next provider, not a fact about one subcomponent. */
export class ResolverFailureError extends Error {
  override name = 'ResolverFailureError'
}

/** caliper keeps one value per JSDoc tag; Storybook lists every value. */
export function tagLists(tags: Record<string, string>): Record<string, string[]> | undefined {
  const entries = Object.entries(tags)
  return entries.length > 0 ? Object.fromEntries(entries.map(([tag, value]) => [tag, [value]])) : undefined
}

/** Says there is no component `name` in `path`, and which ones the file does have. */
export function noComponent(session: DocgenSession, name: string, path: string): string {
  const names = session.namesIn(path)
  const choice = names.length > 0 ? `; its components are ${names.join(', ')}` : ''
  return `caliper-docgen found no component ${name} in ${path}${choice}`
}

/** `session.documentationMany`, but when the batch fails each key is asked alone, so one failing key is only its own. */
export async function documentEach(
  session: DocgenSession,
  keys: readonly string[],
): Promise<Map<string, Documentation | Error>> {
  try {
    return await session.documentationMany(keys)
  } catch {
    const unique = [...new Set(keys)]
    const each = await Promise.all(
      unique.map((key) =>
        session
          .documentation(key)
          .catch((error: unknown) => (error instanceof Error ? error : new Error(String(error)))),
      ),
    )
    return new Map(unique.map((key, i) => [key, each[i]!]))
  }
}

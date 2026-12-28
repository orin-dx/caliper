// Runs in Storybook's docgen worker thread (`experimental_docgenProvider`). Resolves `meta.component` and declared
// subcomponents in a caliper-docgen session and converts docs via React's rules; anything unhandled falls through.

import { readFile } from 'node:fs/promises'
import type { RdtComponentDoc } from 'caliper-docgen-napi'
import {
  STORY_FILE_TEST_REGEXP,
  extractDeclaredSubcomponents,
  getComponentIdFromEntry,
  getStoryImportPathFromEntry,
} from 'storybook/internal/common'
import { extractComponentDescription, extractDescription, loadCsf } from 'storybook/internal/csf-tools'
import { logger } from 'storybook/internal/node-logger'
import type { DocgenMiddleware, DocgenPayload, IndexEntry } from 'storybook/internal/types'
import { type ExtractArgTypes, loadExtractArgTypes, toArgTypes } from './arg-types.js'
import type { CaliperStorybookOptions } from './index.js'
import { type Answered, Background, settle } from './background.js'
import { Completions } from './lifecycle.js'
import { channel, registerExitDisposer, type Link, type ToDevServer, type ToProvider } from './live.js'
import { canonicalPath } from './lookups.js'
import { DocgenSession, type Documentation, type SessionBinding } from './session.js'
import {
  type LocatedComponent,
  ResolverFailureError,
  type StoryFile,
  createComponentLocator,
  noComponent,
  storyFor,
  tagLists,
} from './story.js'
import { assertValidOptions } from './validate.js'

type Subcomponent = NonNullable<DocgenPayload['subcomponents']>[string]

/** A `DocgenMiddleware` with a cleanup hook that closes its native session and `BroadcastChannel`. */
export type DisposableDocgenMiddleware = DocgenMiddleware & { dispose(): Promise<void> }

export function createDocgenProvider(
  options: CaliperStorybookOptions = {},
  binding?: SessionBinding,
  link: Link<ToDevServer, ToProvider> = channel(),
): DisposableDocgenMiddleware {
  assertValidOptions(options)
  const cwd = canonicalPath(process.cwd())
  const sessionOptions = {
    srcDirs: (options.srcDirs ?? ['src']).map((dir) => canonicalPath(dir, cwd)),
    exclude: options.exclude,
    tsconfigPath: options.tsconfigPath && canonicalPath(options.tsconfigPath, cwd),
    skipHtmlProps: options.skipHtmlProps,
    htmlAttributes: options.htmlAttributes,
    cache: options.cache,
    loadDependencies: options.loadDependencies ?? true,
    collapseInheritedProps: options.collapseInheritedProps ?? 'dependencies',
    lazy: options.lazy,
    checker: options.checker,
    semanticWaitMs: options.semanticWaitMs,
    semanticWaitEmptyMs: options.semanticWaitEmptyMs,
  }
  let sessionPromise: Promise<DocgenSession> | undefined
  let activeSession: DocgenSession | undefined
  let disposed = false
  async function getSession(): Promise<DocgenSession> {
    if (disposed) throw new Error('the docgen provider is disposed')
    sessionPromise ??= (async () => {
      const created = new DocgenSession(sessionOptions, binding ?? (await import('caliper-docgen-napi')))
      if (disposed) created.close()
      else activeSession = created
      return created
    })()
    const attempt = sessionPromise
    try {
      return await attempt
    } catch (error) {
      if (sessionPromise === attempt) sessionPromise = undefined
      throw error
    }
  }
  let startFailureReported = false
  let started = false
  let refreshFailureReported = false

  async function freshSession(): Promise<DocgenSession> {
    try {
      const session = await getSession()
      await session.fresh()
      started = true
      startFailureReported = false
      refreshFailureReported = false
      return session
    } catch (error) {
      const { message } = error as Error
      if (!started && !startFailureReported) {
        startFailureReported = true
        logger.warn(`[caliper-docgen] could not start: ${message}; Storybook's own docgen answers instead`)
      } else if (started && !refreshFailureReported) {
        refreshFailureReported = true
        logger.warn(`[caliper-docgen] could not refresh: ${message}; Storybook's own docgen answers instead`)
      }
      throw error
    }
  }
  const locate = createComponentLocator()
  const fallback = options.fallback ?? 'degraded'
  let extractArgTypes: Promise<ExtractArgTypes> | undefined
  const reported = new Set<string>()

  function reportFallback(key: string, reason: string): void {
    if (reported.has(key)) return
    reported.add(key)
    logger.warn(`[caliper-docgen] ${key}: ${reason}; Storybook's own docgen answers instead`)
  }

  function unwrapDoc(
    session: DocgenSession,
    { key, path }: LocatedComponent,
    { documentation, answered }: { documentation: Documentation; answered: Answered },
  ): RdtComponentDoc {
    const { doc, degradedBy, awaitsChecker, revision } = documentation
    answered.revision = Math.max(answered.revision, revision)
    if (awaitsChecker && !answered.pending.includes(key)) answered.pending.push(key)
    if (fallback === 'degraded' && degradedBy.length > 0) {
      const reason = degradedBy.join('; ')
      reportFallback(key, reason)
      throw new Error(`${key}'s props may be incomplete: ${reason}`)
    }
    if (!doc) throw new Error(noComponent(session, key, path))
    return doc
  }

  async function argTypes(doc: RdtComponentDoc): Promise<DocgenPayload['argTypes']> {
    extractArgTypes ??= loadExtractArgTypes()
    return toArgTypes(doc, await extractArgTypes)
  }

  async function buildSubcomponent(input: {
    session: DocgenSession
    importPath: string
    declaration: { name: string; componentName: string }
    located: LocatedComponent | undefined
    locateError: Error | undefined
    docsByKey: ReadonlyMap<string, Documentation>
    answered: Answered
  }): Promise<Subcomponent> {
    const { session, importPath, declaration, located, locateError, docsByKey, answered } = input
    try {
      if (locateError) throw locateError
      const doc = unwrapDoc(session, located!, { documentation: docsByKey.get(located!.key)!, answered })
      const { description, summary, jsDocTags } = extractComponentDescription(
        undefined,
        doc.description || undefined,
        tagLists(doc.tags),
      )
      return {
        name: declaration.name,
        path: located!.path,
        description,
        summary,
        jsDocTags,
        argTypes: await argTypes(doc),
      }
    } catch (error) {
      if (error instanceof ResolverFailureError) throw error
      return {
        name: declaration.name,
        path: importPath,
        jsDocTags: {},
        error: {
          name: 'No component import found',
          message: `${declaration.componentName}: ${(error as Error).message}`,
        },
      }
    }
  }

  async function storyFile(entry: IndexEntry, importPath: string): Promise<StoryFile> {
    const storyPath = canonicalPath(importPath, cwd)
    const code = await readFile(storyPath, 'utf8')
    const csf = loadCsf(code, { fileName: storyPath, makeTitle: () => entry.title }).parse()
    return { csf, storyPath, importPath }
  }

  /**
   * One native batch for the keys; when it fails, each key alone, so a failing component is its own failure and the
   * rest of the story is still documented.
   */
  async function documentKeys(session: DocgenSession, keys: string[]) {
    try {
      return { docsByKey: await session.documentationMany(keys), failures: new Map<string, Error>() }
    } catch {
      const docsByKey = new Map<string, Documentation>()
      const failures = new Map<string, Error>()
      for (const key of new Set(keys)) {
        try {
          docsByKey.set(key, await session.documentation(key))
        } catch (error) {
          failures.set(key, error as Error)
        }
      }
      return { docsByKey, failures }
    }
  }

  async function document(entry: IndexEntry, importPath: string, answered: Answered): Promise<DocgenPayload> {
    const { csf, storyPath } = await storyFile(entry, importPath)
    const session = await freshSession()
    answered.revision = Math.max(answered.revision, session.revision)
    const declared = extractDeclaredSubcomponents(csf)
    const locatedSubs = declared.map((declaration) => {
      try {
        return {
          declaration,
          located: locate(session, storyFor(csf, storyPath, declaration.componentName), storyPath),
          locateError: undefined as Error | undefined,
        }
      } catch (error) {
        if (error instanceof ResolverFailureError) throw error
        return { declaration, located: undefined, locateError: error as Error }
      }
    })
    let locatedMain: LocatedComponent | undefined
    let mainLocateError: Error | undefined
    try {
      locatedMain = locate(session, csf, storyPath)
    } catch (error) {
      if (error instanceof ResolverFailureError) throw error
      mainLocateError = error as Error
    }
    const allKeys = locatedSubs.flatMap(({ located }) => (located ? [located.key] : []))
    if (locatedMain) allKeys.push(locatedMain.key)
    const { docsByKey, failures } = await documentKeys(session, allKeys)

    const subcomponents = Object.fromEntries(
      await Promise.all(
        locatedSubs.map(async (sub) => [
          sub.declaration.name,
          await buildSubcomponent({
            session,
            importPath,
            ...sub,
            locateError: sub.locateError ?? (sub.located && failures.get(sub.located.key)),
            docsByKey,
            answered,
          }),
        ]),
      ),
    )
    if (mainLocateError) throw mainLocateError
    if (locatedMain && failures.has(locatedMain.key)) throw failures.get(locatedMain.key)
    const doc = unwrapDoc(session, locatedMain!, { documentation: docsByKey.get(locatedMain!.key)!, answered })
    const { description, summary, jsDocTags } = extractComponentDescription(
      extractDescription(csf._metaStatement, csf.editor) || undefined,
      doc.description || undefined,
      tagLists(doc.tags),
    )
    return {
      id: getComponentIdFromEntry(entry),
      name: csf._meta?.component ?? entry.title.split('/').at(-1)!.replaceAll(/\s+/g, ''),
      path: importPath,
      description,
      summary,
      jsDocTags,
      argTypes: await argTypes(doc),
      ...(declared.length > 0 ? { subcomponents } : {}),
    }
  }

  async function keysOf(entry: IndexEntry): Promise<string[]> {
    const importPath = getStoryImportPathFromEntry(entry)
    if (!importPath || !STORY_FILE_TEST_REGEXP.test(importPath)) return []
    const { csf, storyPath } = await storyFile(entry, importPath)
    await freshSession()
    const session = await getSession()
    const names = [undefined, ...extractDeclaredSubcomponents(csf).map(({ componentName }) => componentName)]
    return names.flatMap((name) => {
      try {
        return [locate(session, name ? storyFor(csf, storyPath, name) : csf, storyPath).key]
      } catch {
        return []
      }
    })
  }

  const background = new Background({ session: getSession, keysOf }, link)
  const completions = new Completions<DocgenPayload | undefined>()
  const closeResources = () => {
    disposed = true
    activeSession?.close()
    activeSession = undefined
    link.close?.()
  }
  const unregisterExit = registerExitDisposer(closeResources)

  return Object.assign(
    ((next) => async (input) => {
      const importPath = getStoryImportPathFromEntry(input.entry)
      if (!importPath || !STORY_FILE_TEST_REGEXP.test(importPath)) return next(input)
      const id = getComponentIdFromEntry(input.entry)
      const version = completions.start()
      const answered: Answered = { pending: [], revision: await background.revision() }
      const payload = await settle(
        () => document(input.entry, importPath, answered),
        () => next(input),
        importPath,
      )
      const kept = completions.complete(id, version, payload)
      if (kept.announce) await background.answered({ component: id, ...answered })
      return kept.payload
    }) as DocgenMiddleware,
    {
      async dispose(): Promise<void> {
        unregisterExit()
        disposed = true
        const pending = sessionPromise
        sessionPromise = undefined
        if (pending) {
          try {
            const session = await pending
            session.close()
          } catch {
            // A failed session start created nothing to close.
          }
        }
        closeResources()
      },
    },
  )
}

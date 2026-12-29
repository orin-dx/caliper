// The two provider shapes of Storybook 11: one input and one payload up to 11.0.7, a batch of inputs and one settled
// result per input from 11.0.8.

import { STORY_FILE_TEST_REGEXP, getStoryImportPathFromEntry } from 'storybook/internal/common'
import type { DocgenPayload, DocgenProvider, DocgenProviderInput } from 'storybook/internal/types'

/** The provider shape of Storybook 11.0.0 to 11.0.7. 11.0.8 batches (`DocgenProvider`). */
export type SingleDocgenProvider = (input: DocgenProviderInput) => Promise<DocgenPayload | undefined>

/** Answers either shape; Storybook calls it with the shape of the `next` provider it wraps. */
export type CompatibleDocgenProvider = DocgenProvider & SingleDocgenProvider

/** Documents one story file's component, asking `next` for it when it can't. */
export type AnswerStory = (
  input: DocgenProviderInput,
  importPath: string,
  next: SingleDocgenProvider,
) => Promise<DocgenPayload | undefined>

/** The import path of the story file an input names, or `undefined` when it names no story file. */
function storyImportPath({ entry }: DocgenProviderInput): string | undefined {
  const importPath = getStoryImportPathFromEntry(entry)
  return importPath && STORY_FILE_TEST_REGEXP.test(importPath) ? importPath : undefined
}

function isBatch(
  inputs: readonly DocgenProviderInput[] | DocgenProviderInput,
): inputs is readonly DocgenProviderInput[] {
  return Array.isArray(inputs)
}

interface Waiting {
  input: DocgenProviderInput
  resolve(payload: DocgenPayload | undefined): void
  reject(error: unknown): void
}

/**
 * Gathers what a batch hands on, the inputs that name no story file and the story inputs whose answer falls back, into
 * one call to the next provider, sent once every story input is answered or waiting: it shares its work across them, as
 * Storybook intends, even when the session can't start and every input falls back.
 */
function handOnTogether(provider: DocgenProvider, stories: number) {
  let active = stories
  let queue: Waiting[] = []
  const send = async (batch: Waiting[]) => {
    try {
      const results = await provider(batch.map(({ input }) => input))
      for (const [index, { resolve, reject }] of batch.entries()) {
        const result = results[index]
        if (result?.status === 'rejected') reject(result.reason)
        else resolve(result?.value)
      }
    } catch (error) {
      for (const { reject } of batch) reject(error)
    }
  }
  const flush = () => {
    if (active > 0 || queue.length === 0) return
    const batch = queue
    queue = []
    void send(batch)
  }
  const handOn: SingleDocgenProvider = (input) =>
    // oxlint-disable-next-line promise/avoid-new -- settled by the one batched call that `flush` sends
    new Promise((resolve, reject) => {
      queue.push({ input, resolve, reject })
    })
  return {
    handOn,
    fallBack(input: DocgenProviderInput): Promise<DocgenPayload | undefined> {
      const payload = handOn(input)
      active--
      flush()
      return payload
    },
    answered(): void {
      active--
      flush()
    },
    flush,
  }
}

/**
 * Wraps `next` in whichever shape it has. In a batch, every input is answered concurrently and keeps its place, and
 * the inputs handed on go to `next` together.
 */
export function bothShapes(next: DocgenProvider | SingleDocgenProvider, answer: AnswerStory): CompatibleDocgenProvider {
  return ((inputs: readonly DocgenProviderInput[] | DocgenProviderInput) => {
    if (!isBatch(inputs)) {
      const single = next as SingleDocgenProvider
      const importPath = storyImportPath(inputs)
      return importPath ? answer(inputs, importPath, single) : single(inputs)
    }
    const stories = inputs.map((input) => storyImportPath(input))
    const gate = handOnTogether(next as DocgenProvider, stories.filter(Boolean).length)
    const results = inputs.map((input, index) => {
      const importPath = stories[index]
      if (!importPath) return gate.handOn(input)
      let fellBack = false
      return (async () => {
        try {
          return await answer(input, importPath, (asked) => {
            fellBack = true
            return gate.fallBack(asked)
          })
        } finally {
          if (!fellBack) gate.answered()
        }
      })()
    })
    gate.flush()
    return Promise.allSettled(results) satisfies ReturnType<DocgenProvider>
  }) as CompatibleDocgenProvider
}

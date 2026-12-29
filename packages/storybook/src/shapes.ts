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

function unsettle(result: PromiseSettledResult<DocgenPayload | undefined> | undefined): DocgenPayload | undefined {
  if (result?.status === 'rejected') throw result.reason
  return result?.value
}

/**
 * Wraps `next` in whichever shape it has. In a batch, every input is answered concurrently and keeps its place; the
 * inputs that name no story file go to `next` in one call, so it shares its work across them as Storybook intends.
 */
export function bothShapes(next: DocgenProvider | SingleDocgenProvider, answer: AnswerStory): CompatibleDocgenProvider {
  return ((inputs: readonly DocgenProviderInput[] | DocgenProviderInput) => {
    if (!isBatch(inputs)) {
      const single = next as SingleDocgenProvider
      const importPath = storyImportPath(inputs)
      return importPath ? answer(inputs, importPath, single) : single(inputs)
    }
    const batched = next as DocgenProvider
    const one: SingleDocgenProvider = async (input) => {
      const [result] = await batched([input])
      return unsettle(result)
    }
    const passed = inputs.filter((input) => !storyImportPath(input))
    const handedOn = passed.length > 0 ? batched(passed) : Promise.resolve([])
    let passedIndex = 0
    return Promise.allSettled(
      inputs.map((input) => {
        const importPath = storyImportPath(input)
        if (importPath) return answer(input, importPath, one)
        const index = passedIndex++
        return (async () => {
          const results = await handedOn
          return unsettle(results[index])
        })()
      }),
    ) satisfies ReturnType<DocgenProvider>
  }) as CompatibleDocgenProvider
}

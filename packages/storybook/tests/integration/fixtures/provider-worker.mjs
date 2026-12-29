// Runs the built provider inside a worker thread, as Storybook's docgen worker does: each message is one docgen request,
// sent in Storybook 11.0.8's batched shape.
// `workerData` holds options added to the defaults below.
import { parentPort, workerData } from 'node:worker_threads'
import { createDocgenProvider } from '../../../dist/provider.js'

const provider = (await createDocgenProvider({ srcDirs: ['src'], ...workerData }))(async (inputs) =>
  inputs.map(() => ({ status: 'fulfilled', value: { id: 'next' } })),
)

parentPort.on('message', async (entry) => {
  const [result] = await provider([{ entry }])
  // oxlint-disable-next-line unicorn/require-post-message-target-origin -- a worker port has no origin
  parentPort.postMessage(result.status === 'fulfilled' ? result.value : { error: String(result.reason) })
})

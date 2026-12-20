import type { TestProject } from 'vitest/node'

import serve from '../serve'

type Server = { close: () => Promise<void> }
type Launch = () => Promise<Server & { wsEndpoint: () => string }>

const mocks = vi.hoisted(() => ({
  preview: vi.fn<() => Promise<Server & { resolvedUrls: { local: string[] } }>>(),
  chromium: vi.fn<Launch>(),
  webkit: vi.fn<Launch>()
}))

vi.mock('vite', () => ({ preview: mocks.preview }))
vi.mock('playwright', () => ({
  chromium: { launchServer: mocks.chromium },
  webkit: { launchServer: mocks.webkit }
}))

function run() {
  const context: Record<string, string> = {}
  const cleanup: (() => Promise<void>)[] = []
  const vitest = {
    getProvidedContext: () => context,
    onClose: (close: () => Promise<void>) => cleanup.push(close),
    provide: (name: string, endpoint: string) => {
      context[name] = endpoint
    }
  }
  const close = vi.fn<() => Promise<void>>(() => Promise.resolve())
  mocks.preview.mockResolvedValue({ close, resolvedUrls: { local: ['http://localhost/'] } })
  mocks.chromium.mockResolvedValue({ close, wsEndpoint: () => 'ws://chromium' })
  mocks.webkit.mockResolvedValue({ close, wsEndpoint: () => 'ws://webkit' })
  return {
    close,
    context,
    finish: () => Promise.all(cleanup.map(dispose => dispose())),
    start: (name: string) => serve({ config: { name, root: '.' }, vitest } as unknown as TestProject)
  }
}

afterEach(() => vi.clearAllMocks())

it('shares Chromium across page projects and starts WebKit only for render', async () => {
  const session = run()
  await session.start('fit')
  await session.start('pages')
  expect(mocks.webkit).not.toHaveBeenCalled()
  await session.start('render')
  expect(mocks.preview).toHaveBeenCalledOnce()
  expect(mocks.chromium).toHaveBeenCalledOnce()
  expect(mocks.webkit).toHaveBeenCalledOnce()
  expect(session.context).toStrictEqual({
    chromium: 'ws://chromium',
    siteUrl: 'http://localhost/',
    webkit: 'ws://webkit'
  })
  await session.finish()
  expect(session.close).toHaveBeenCalledTimes(3)
})

it('registers both earlier servers for cleanup even when WebKit fails to launch', async () => {
  const session = run()
  mocks.webkit.mockRejectedValueOnce(new Error('launch failed'))
  await expect(session.start('render')).rejects.toThrow('launch failed')
  await session.finish()
  expect(session.close).toHaveBeenCalledTimes(2)
})

import type { TestProject } from 'vitest/node'

import { chromiumSession } from '../../../site/.vitepress/lib/config/chromium.ts'
import serve from '../serve.ts'

type Server = { close: () => Promise<void> }
type Launch = () => Promise<Server & { wsEndpoint: () => string }>

const mocks = vi.hoisted(() => ({
  preview: vi.fn<() => Promise<Server & { resolvedUrls: { local: string[] } }>>(),
  command: vi.fn<(args: string[]) => string>(),
  chromium: vi.fn<Launch>(),
  webkit: vi.fn<Launch>()
}))

vi.mock('vite', () => ({ preview: mocks.preview }))
vi.mock('node:child_process', () => ({
  execFile: (_: string, args: string[], _options: object, done: (error: null, output: { stdout: string }) => void) => {
    done(null, { stdout: mocks.command(args) })
  }
}))
vi.mock('playwright', () => ({
  chromium: { launchServer: mocks.chromium },
  webkit: { launchServer: mocks.webkit }
}))

function run(...projects: string[]) {
  const context: Record<string, unknown> = {}
  const cleanup: (() => Promise<void>)[] = []
  const vitest = {
    projects: projects.map(name => ({ name })),
    getProvidedContext: () => context,
    onClose: (close: () => Promise<void>) => cleanup.push(close),
    provide: (name: string, endpoint: unknown) => {
      context[name] = endpoint
    }
  }
  const close = vi.fn<() => Promise<void>>(() => Promise.resolve())
  mocks.preview.mockResolvedValue({ close, resolvedUrls: { local: ['http://localhost/'] } })
  mocks.command.mockReturnValue('ws://chromium\n')
  mocks.chromium.mockResolvedValue({ close, wsEndpoint: () => 'ws://shell' })
  mocks.webkit.mockResolvedValue({ close, wsEndpoint: () => 'ws://webkit' })
  return {
    close,
    context,
    finish: () => Promise.all(cleanup.map(dispose => dispose())),
    start: (name: string) => serve({ config: { name, root: '.' }, vitest } as unknown as TestProject)
  }
}

beforeEach(() => {
  vi.stubEnv('PROSE_CHROMIUM', '/pinned/chromium')
})
afterEach(() => vi.clearAllMocks())

it('requires the pinned executable before launching Chromium', async () => {
  vi.stubEnv('PROSE_CHROMIUM', '')
  await expect(chromiumSession().open('about:blank')).rejects.toThrow('headless shell')
  expect(mocks.command).not.toHaveBeenCalled()
})

it('resizes only the Chromium session that opened the smoke test', async () => {
  const session = chromiumSession()
  mocks.command.mockReturnValue('')
  await session.open('http://localhost/')
  await session.viewport(1280, 720)
  await session.close()
  const id = mocks.command.mock.calls[0]![0][1]
  expect(mocks.command).toHaveBeenNthCalledWith(2, ['--session', id, 'set', 'viewport', '1280', '720'])
  expect(mocks.command).toHaveBeenLastCalledWith(['--session', id, 'close'])
})

it('shares one Chromium endpoint across page projects', async () => {
  const session = run('fit', 'pages')
  await session.start('fit')
  await session.start('pages')
  expect(mocks.webkit).not.toHaveBeenCalled()
  expect(mocks.preview).toHaveBeenCalledOnce()
  const flags = ['--session', expect.stringMatching(/^prose-/)]
  expect(mocks.command.mock.calls).toStrictEqual([
    [[...flags, '--executable-path', '/pinned/chromium', '--args', '--mute-audio', 'open', 'about:blank']],
    [[...flags, 'get', 'cdp-url']]
  ])
  expect(session.context).toStrictEqual({
    chromium: { cdp: true, endpoint: 'ws://chromium' },
    siteUrl: 'http://localhost/'
  })
  await session.finish()
  expect(mocks.command).toHaveBeenLastCalledWith([...flags, 'close'])
  expect(session.close).toHaveBeenCalledOnce()
})

it('shares both engines when a page project starts before render', async () => {
  const session = run('pages', 'render')
  await session.start('pages')
  expect(mocks.webkit).not.toHaveBeenCalled()
  await session.start('render')
  expect(mocks.command).not.toHaveBeenCalled()
  expect(mocks.chromium).toHaveBeenCalledOnce()
  expect(mocks.webkit).toHaveBeenCalledOnce()
  expect(session.context.chromium).toStrictEqual({ cdp: false, endpoint: 'ws://shell' })
  await session.finish()
  expect(session.close).toHaveBeenCalledTimes(3)
})

it('registers both earlier servers for cleanup even when WebKit fails to launch', async () => {
  const session = run('render')
  mocks.webkit.mockRejectedValueOnce(new Error('launch failed'))
  await expect(session.start('render')).rejects.toThrow('launch failed')
  await session.finish()
  expect(session.close).toHaveBeenCalledTimes(2)
})

it('closes Chromium and the preview if endpoint discovery fails', async () => {
  const session = run()
  mocks.command.mockReturnValueOnce('').mockImplementationOnce(() => {
    throw new Error('no endpoint')
  })
  await expect(session.start('fit')).rejects.toThrow('no endpoint')
  await session.finish()
  expect(mocks.command).toHaveBeenLastCalledWith(['--session', expect.any(String), 'close'])
  expect(session.close).toHaveBeenCalledOnce()
})

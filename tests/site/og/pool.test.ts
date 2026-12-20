import { renderCards } from '../../../site/.vitepress/lib/og/render/pool'

type Emit = (event: string, value: unknown) => void

const { rasterize, start, terminate } = vi.hoisted(() => ({
  rasterize : vi.fn<() => Uint8Array>(),
  start     : vi.fn<(emit: Emit) => void>(),
  terminate : vi.fn<() => void>()
}))

vi.mock('node:worker_threads', () => ({
  Worker: class {
    terminate = terminate
    private readonly handlers = new Map<string, (value: unknown) => void>()

    constructor() {
      queueMicrotask(() => start((event, value) => this.handlers.get(event)?.(value)))
    }

    once(event: string, handle: (value: unknown) => void) {
      this.handlers.set(event, handle)
    }
  }
}))

vi.mock('../../../site/.vitepress/lib/og/render/icon', () => ({ iconSvg: () => Promise.resolve('<svg/>') }))
vi.mock('@resvg/resvg-js', () => ({
  Resvg: function Resvg() {
    return { render: () => ({ asPng: rasterize }) }
  }
}))

const brand = {
  fonts            : [],
  glyph            : 'g',
  titleWithTagline : { aspect: 1, src: 't' },
  wordmark         : { aspect: 1, src: 'w' }
}

const task = { card: 'icon', key: 'key', outputPath: 'guide/start.png' } as const
const serial = new Uint8Array([1])

describe('renderCards', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    rasterize.mockReturnValue(serial)
  })

  it.each([0, 1])('falls back when a worker exits with code %i before posting', async code => {
    start.mockImplementation(emit => emit('exit', code))
    await expect(renderCards(brand, null, [task])).resolves.toStrictEqual([
      { key: task.key, outputPath: task.outputPath, png: serial }
    ])
    expect(terminate).not.toHaveBeenCalled()
    expect(rasterize).toHaveBeenCalledOnce()
  })

  it('keeps the message through a late error and exit', async () => {
    const cards = [{ key: task.key, outputPath: task.outputPath, png: new Uint8Array([2]) }]
    start.mockImplementation(emit => {
      emit('message', cards)
      emit('error', new Error('late'))
      emit('exit', 1)
    })
    await expect(renderCards(brand, null, [task])).resolves.toStrictEqual(cards)
    expect(terminate).toHaveBeenCalledOnce()
    expect(rasterize).not.toHaveBeenCalled()
  })

  it('reports the page and original error when serial rendering also fails', async () => {
    start.mockImplementation(emit => {
      emit('error', new Error('worker failed'))
      emit('exit', 1)
    })
    const cause = new Error('invalid SVG')
    rasterize.mockImplementation(() => { throw cause })
    await expect(renderCards(brand, null, [task])).rejects.toMatchObject({
      cause, message: expect.stringContaining(task.outputPath)
    })
    expect(terminate).toHaveBeenCalledOnce()
    expect(rasterize).toHaveBeenCalledOnce()
  })
})

// @vitest-environment happy-dom
import { counted, settled } from '../../../site/.vitepress/lib/shared/page-work'

describe('counted', () => {
  it('holds settled back until a running job ends', async () => {
    let release!: () => void
    const events: string[] = []
    const job = counted(() => new Promise<void>(resolve => { release = resolve })).then(() => events.push('job'))
    const done = settled().then(() => events.push('settled'))
    release()
    await Promise.all([job, done])
    expect(events).toStrictEqual(['job', 'settled'])
  })

  it('settles at once with no job running and returns the job result', async () => {
    await expect(settled()).resolves.toBeUndefined()
    await expect(counted(() => Promise.resolve(7))).resolves.toBe(7)
  })

  it('counts a job that throws as ended', async () => {
    await expect(counted(() => Promise.reject(new Error('x')))).rejects.toThrow('x')
    await expect(settled()).resolves.toBeUndefined()
  })

  it('publishes settled on the page', () => {
    expect((globalThis as unknown as { pageWork: { settled: unknown } }).pageWork.settled).toBe(settled)
  })
})

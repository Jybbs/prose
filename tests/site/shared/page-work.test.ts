// @vitest-environment happy-dom
import { tracked, settled } from '../../../site/.vitepress/lib/shared/page-work'

describe('tracked', () => {
  it('holds settled back until a running job ends', async () => {
    let release!: () => void
    const events: string[] = []
    const job = tracked(
      () =>
        new Promise<void>(resolve => {
          release = resolve
        })
    ).then(() => events.push('job'))
    const done = settled().then(() => events.push('settled'))
    release()
    await Promise.all([job, done])
    expect(events).toStrictEqual(['job', 'settled'])
  })

  it("holds settled back for a job the last job's continuation starts", async () => {
    let release!: () => void
    let follow!: () => void
    const events: string[] = []
    const first = tracked(
      () =>
        new Promise<void>(resolve => {
          release = resolve
        })
    )
    void first.then(() =>
      tracked(
        () =>
          new Promise<void>(resolve => {
            follow = resolve
          })
      )
    )
    const done = settled().then(() => events.push('settled'))
    release()
    await first
    for (let turn = 0; turn < 3; turn++)
      await new Promise<void>(resolve => {
        setTimeout(resolve, 0)
      })
    expect(events).toStrictEqual([])
    follow()
    await done
    expect(events).toStrictEqual(['settled'])
  })

  it('settles at once with no job running and returns the job result', async () => {
    await expect(settled()).resolves.toBeUndefined()
    await expect(tracked(() => Promise.resolve(7))).resolves.toBe(7)
  })

  it('counts a job that throws as ended', async () => {
    await expect(tracked(() => Promise.reject(new Error('x')))).rejects.toThrow('x')
    await expect(settled()).resolves.toBeUndefined()
  })

  it('publishes settled on the page', () => {
    expect((globalThis as unknown as { pageWork: { settled: unknown } }).pageWork.settled).toBe(settled)
  })
})

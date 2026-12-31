// @vitest-environment happy-dom
import { mount } from '@vue/test-utils'
import { type Component, defineComponent, h } from 'vue'

import { settled, tracked, trackedComponent } from '../../../site/.vitepress/lib/shared/page-work'

describe('trackedComponent', () => {
  it('holds settled back until the component has loaded and rendered', async () => {
    let release!: (component: Component) => void
    const deferred = trackedComponent(
      () =>
        new Promise<Component>(resolve => {
          release = resolve
        })
    )
    const wrapper = mount(defineComponent({ render: () => h('div', h(deferred)) }))
    const seen: string[] = []
    const done = settled().then(() => seen.push(wrapper.html({ raw: true })))
    for (let turn = 0; turn < 3; turn++)
      await new Promise<void>(resolve => {
        setTimeout(resolve, 0)
      })
    expect(seen).toStrictEqual([])
    release(defineComponent({ render: () => h('p', 'loaded') }))
    await done
    expect(seen).toStrictEqual(['<div><p>loaded</p></div>'])
    wrapper.unmount()
  })
})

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

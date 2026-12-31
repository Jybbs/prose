// Counts the formatter, highlighter, morph, and deferred component work the page
// has under way and publishes `settled` on `globalThis.pageWork`, which resolves
// once the count reaches zero and a macrotask hop later still holds it there, so
// the README recorder and the page audits step on the page's own signal rather
// than on real-time pauses.
import { type AsyncComponentLoader, type Component, defineAsyncComponent } from 'vue'

let count = 0
const waiters: (() => void)[] = []

export async function tracked<T>(job: () => Promise<T>): Promise<T> {
  count++
  try {
    return await job()
  } finally {
    if (--count === 0) waiters.splice(0).forEach(wake => wake())
  }
}

// The hop uses a `MessageChannel`, which the recorder's paused page clock
// leaves running, so continuations queued behind the last job land first.
export function settled(): Promise<void> {
  return new Promise(resolve => {
    const wait = (): void => {
      if (count > 0) {
        waiters.push(wait)
        return
      }
      const { port1, port2 } = new MessageChannel()
      port1.addEventListener('message', () => {
        port1.close()
        if (count === 0) resolve()
        else wait()
      })
      port1.start()
      port2.postMessage(null)
    }
    wait()
  })
}

// Defines an async component whose chunk loads as a tracked job, so `settled`
// resolves only after the component has loaded, hydrated, and rendered.
export function trackedComponent<T extends Component>(loader: AsyncComponentLoader<T>): T {
  return defineAsyncComponent(() => tracked(loader))
}

Object.assign(globalThis, { pageWork: { settled } })

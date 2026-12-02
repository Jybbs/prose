// Counts the formatter, highlighter, and morph work the page has under way and
// publishes `settled` on `globalThis.pageWork`, which resolves once the count
// reaches zero and a macrotask hop later still holds it there, so the README
// recorder steps on the page's own signal rather than on real-time pauses.
let count = 0
const waiters: (() => void)[] = []

export async function counted<T>(job: () => Promise<T>): Promise<T> {
  count++
  try {
    return await job()
  }
  finally {
    if (--count === 0) waiters.splice(0).forEach(wake => wake())
  }
}

// The hop rides a `MessageChannel`, which the recorder's paused page clock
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

Object.assign(globalThis, { pageWork: { settled } })

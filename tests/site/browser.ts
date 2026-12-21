import { chromium, webkit } from 'playwright'
import type { Browser } from 'playwright'
import { inject } from 'vitest'

export const ENGINES = { chromium, webkit }
export type Engine = keyof typeof ENGINES

// Closing a connected client disposes only the contexts it created.
export function connect(engine: Engine): Promise<Browser> {
  if (engine === 'webkit') return webkit.connect(inject(engine))
  const { cdp, endpoint } = inject(engine)
  // A CDP client sees other suites' pages in its default context. Applying
  // defaults there resets their color scheme and reduced motion preferences.
  return cdp ? chromium.connectOverCDP(endpoint, { noDefaults: true }) : chromium.connect(endpoint)
}

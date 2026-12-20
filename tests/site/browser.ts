import { chromium, webkit } from 'playwright'
import type { Browser } from 'playwright'
import { inject } from 'vitest'

export const ENGINES = { chromium, webkit }
export type Engine = keyof typeof ENGINES

// Closing a connected client disposes only the contexts it created.
export function connect(engine: Engine): Promise<Browser> {
  return ENGINES[engine].connect(inject(engine))
}

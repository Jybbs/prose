import path from 'node:path'

import { chromium, webkit } from 'playwright'
import { preview } from 'vite'
import type { TestProject } from 'vitest/node'

declare module 'vitest' {
  export interface ProvidedContext {
    chromium: string
    webkit: string
    siteUrl: string
  }
}

// Vitest initializes each selected project in turn. Publish endpoints on the
// root so a combined pages/fit/render run shares the servers across projects.
// Register teardown immediately, including when a later launch fails.
export default async function serve({ config, vitest }: TestProject): Promise<void> {
  const provided = vitest.getProvidedContext()
  if (!provided.siteUrl) {
    const server = await preview({
      appType: 'mpa',
      configFile: false,
      logLevel: 'silent',
      root: path.join(config.root, '.vitepress')
    })
    vitest.onClose(() => server.close())
    vitest.provide('siteUrl', server.resolvedUrls!.local[0]!)
  }

  if (!provided.chromium) {
    const server = await chromium.launchServer({ args: ['--mute-audio'] })
    vitest.onClose(() => server.close())
    vitest.provide('chromium', server.wsEndpoint())
  }
  if (config.name === 'render' && !provided.webkit) {
    const server = await webkit.launchServer()
    vitest.onClose(() => server.close())
    vitest.provide('webkit', server.wsEndpoint())
  }
}

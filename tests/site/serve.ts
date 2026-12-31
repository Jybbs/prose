import path from 'node:path'

import { chromium, webkit } from 'playwright'
import { preview } from 'vite'
import type { TestProject } from 'vitest/node'

import { chromiumSession } from '../../site/.vitepress/lib/config/chromium.ts'
import type { Scheme } from '../../site/.vitepress/lib/shared/palette.ts'

declare module 'vitest' {
  export interface ProvidedContext {
    chromium: { endpoint: string; cdp: boolean }
    scheme: Scheme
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
    if (vitest.projects.some(project => project.name === 'render')) {
      const server = await chromium.launchServer({ args: ['--mute-audio'] })
      vitest.onClose(() => server.close())
      vitest.provide('chromium', { cdp: false, endpoint: server.wsEndpoint() })
    } else {
      const server = chromiumSession()
      vitest.onClose(() => server.close())
      await server.open('about:blank')
      vitest.provide('chromium', { cdp: true, endpoint: await server.endpoint() })
    }
  }
  if (config.name === 'render' && !provided.webkit) {
    const server = await webkit.launchServer()
    vitest.onClose(() => server.close())
    vitest.provide('webkit', server.wsEndpoint())
  }
}

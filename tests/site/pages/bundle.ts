import fs from 'node:fs'
import path from 'node:path'

import type { Browser, BrowserContext, BrowserContextOptions, Page, ViewportSize } from 'playwright'
import { inject } from 'vitest'

export const OPEN_CARD = '[role="dialog"]:visible'

export const PAGES = fs
  .globSync('**/*.html', { cwd: path.resolve(import.meta.dirname, '../../../site/.vitepress/dist') })
  .toSorted()

export const WIDE: ViewportSize = { height: 800, width: 1280 }

const MAX_OPEN_TABS = 8
let openTabs = 0
const waiting: (() => void)[] = []

async function acquireTab(): Promise<void> {
  if (openTabs < MAX_OPEN_TABS) {
    openTabs++
    return
  }
  await new Promise<void>(resolve => {
    waiting.push(resolve)
  })
}

function releaseTab(): void {
  const next = waiting.shift()
  if (next) next()
  else openTabs--
}

// Opens a context on the served bundle that aborts any request to another origin.
export async function bundleContext(browser: Browser, options: BrowserContextOptions): Promise<BrowserContext> {
  const baseURL = inject('siteUrl')
  const { origin } = new URL(baseURL)
  const context = await browser.newContext({ ...options, baseURL, reducedMotion: 'reduce' })
  const scheme = options.colorScheme
  if (scheme === 'dark' || scheme === 'light') {
    await context.addInitScript(value => localStorage.setItem('vitepress-theme-appearance', value), scheme)
  }
  await context.route('**/*', route =>
    new URL(route.request().url()).origin === origin ? route.continue() : route.abort()
  )
  return context
}

// Navigates to `file` on the served bundle and waits for the document, Vue
// hydration, the work `pageWork` counts, deferred components included, and
// webfonts to settle without Playwright's fixed `networkidle` lag.
export async function load(page: Page, file: string): Promise<void> {
  const target = file.startsWith('/') ? file : `/${file}`
  await page.goto(target, { waitUntil: 'load' })
  await page.waitForFunction(() => '__vue_app__' in (document.querySelector('#app') ?? {}))
  await page.evaluate(() => window.pageWork!.settled())
  await page.evaluate(() => document.fonts.ready)
}

// Opens the page in the context, capping concurrent open tabs, and returns what
// `measure` reads from it.
export async function open<T>(context: BrowserContext, file: string, measure: (page: Page) => Promise<T>): Promise<T> {
  await acquireTab()
  let page: Page | undefined
  try {
    page = await context.newPage()
    await load(page, file)
    return await measure(page)
  } finally {
    try {
      await page?.close()
    } finally {
      releaseTab()
    }
  }
}

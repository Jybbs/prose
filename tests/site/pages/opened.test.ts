import type { Browser, BrowserContext, Locator, Page } from 'playwright'

import { seedUrl } from '../../../site/.vitepress/lib/sandbox/session'
import { perScheme, SCHEMES } from '../../../site/.vitepress/lib/shared/palette'
import type { Scheme } from '../../../site/.vitepress/lib/shared/palette'

import { audit, prepareAxe } from '../axe'

import { connect } from '../browser'
import { bundleContext, load, OPEN_CARD, open, PAGES, WIDE } from './bundle'

interface State {
  file: string
  name: string
  reach: (control: Locator) => Promise<void>
  scope: string
  trigger: (page: Page) => Locator
}

// The example cards holding an element, outermost first.
const CARD = 'xpath=ancestor::*[contains(concat(" ", normalize-space(@class), " "), " fixture-card ")]'
const KICKER_BUTTON = 'button:has(> .kicker)'
const SANDBOX = (await seedUrl('[rules.align-equals]\nmax-shfit = 4\n', 'x = 1\n'))!.slice(1)

// A page may have several instances of a control, including hidden copies.
const first = (selector: string) => (page: Page) => page.locator(selector).filter({ visible: true }).first()

const opensCard = (act: 'click' | 'hover') => async (control: Locator) => {
  await unfold(control)
  await control[act]()
  await control.page().locator(OPEN_CARD).waitFor()
}

// Opens the example card holding `control`, since a closed card keeps its body
// in place at zero height, where a reader cannot reach the control.
const unfold = async (control: Locator) => {
  const card = control.locator(CARD).last()
  if ((await card.count()) === 0 || (await card.getAttribute('data-open')) !== null) return
  await card.locator('.fixture-card-summary').first().click()
  await card.and(control.page().locator('[data-open]')).waitFor()
}

// Each state has a required example, so a missing control fails its test even
// when no other page offers it. The sandbox examples need a seeded document.
const STATES: readonly State[] = [
  {
    file: 'rules/lint/step-narration.html',
    name: 'a glossary card',
    reach: opensCard('click'),
    scope: OPEN_CARD,
    trigger: first('.glossary-anchor[role="button"]')
  },
  {
    file: 'index.html',
    name: 'a hovered kicker link',
    reach: control => control.hover(),
    scope: 'a.kicker',
    trigger: first('a.kicker')
  },
  {
    file: 'sandbox/index.html',
    name: 'a hovered kicker button',
    reach: control => control.hover(),
    scope: KICKER_BUTTON,
    trigger: first(KICKER_BUTTON)
  },
  {
    file: 'rules/lint/step-narration.html',
    name: 'a lint card',
    reach: opensCard('click'),
    scope: OPEN_CARD,
    trigger: first('.lint-flag[data-rule][tabindex="0"]')
  },
  {
    file: SANDBOX,
    name: 'a flag card',
    reach: opensCard('hover'),
    scope: OPEN_CARD,
    trigger: first('.sandbox-toml-display .lint-flag')
  },
  {
    file: SANDBOX,
    name: 'a filled configuration display',
    reach: control => control.waitFor(),
    scope: '.sandbox-toml-display',
    trigger: first('.sandbox-toml-display .lint-flag')
  },
  {
    file: 'reference/pipeline-order.html',
    name: 'a rule card',
    reach: opensCard('hover'),
    scope: OPEN_CARD,
    trigger: first('.pipeline-order-link[data-rule]')
  },
  {
    file: 'reference/cli.html',
    name: 'a selected and a highlighted listbox row',
    reach: async control => {
      const page = control.page()
      await control.click()
      await page.locator('[role="option"][aria-selected="true"]:visible').waitFor()
      const row = page.locator('[role="option"]:not([aria-selected="true"]):visible').first()
      await row.hover()
      await row.and(page.locator('[data-highlighted]')).waitFor()
    },
    scope: '[role="listbox"]:visible',
    trigger: first('.run-summary-select-trigger')
  },
  {
    file: 'integrations/editor.html',
    name: 'a selected tab',
    reach: async tab => {
      await tab.click()
      await tab.and(tab.page().locator('[aria-selected="true"]')).waitFor()
    },
    scope: '[role="tablist"]',
    trigger: page => page.locator('[role="tab"]:visible').nth(1)
  },
  {
    file: 'index.html',
    name: 'search results highlighting a match',
    reach: async control => {
      const page = control.page()
      await control.click()
      await page.locator('.VPLocalSearchBox input').fill('align')
      await page.locator('.VPLocalSearchBox mark').first().waitFor()
    },
    scope: '.VPLocalSearchBox mark',
    trigger: first('.VPNavBarSearchButton')
  }
]

let browser: Browser
let contexts: Record<Scheme, Promise<BrowserContext>>

beforeAll(async () => {
  browser = await connect('chromium')
  contexts = perScheme(async colorScheme => {
    const context = await bundleContext(browser, { colorScheme, viewport: WIDE })
    await prepareAxe(context)
    return context
  })
})

afterAll(() => browser?.close())

describe.each(SCHEMES)('the opened states in the %s scheme', scheme => {
  it.concurrent.for(STATES)('$name on $file has no axe violations', async (state, { expect }) => {
    await expect(
      open(await contexts[scheme], state.file, async page => {
        await state.reach(state.trigger(page))
        return audit(page, { scope: state.scope })
      })
    ).resolves.toStrictEqual([])
  })

  it.concurrent.for(PAGES)('checks the other available states on %s', async (file, { expect }) => {
    await open(await contexts[scheme], file, async page => {
      const candidates = STATES.filter(state => state.file !== file && state.file !== SANDBOX)
      const visible = await Promise.all(candidates.map(state => state.trigger(page).isVisible()))
      const available = candidates.filter((_, index) => visible[index])
      const failures = []
      for (const [index, state] of available.entries()) {
        if (index > 0) await load(page, file)
        await state.reach(state.trigger(page))
        const findings = await audit(page, { scope: state.scope })
        if (findings.length > 0) failures.push({ findings, state: state.name })
      }
      expect(failures).toStrictEqual([])
    })
  })
})

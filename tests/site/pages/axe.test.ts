import type { Browser, BrowserContext, Page } from 'playwright'

import { seedUrl } from '../../../site/.vitepress/lib/sandbox/session'
import { perScheme, SCHEMES } from '../../../site/.vitepress/lib/shared/palette'
import type { Scheme } from '../../../site/.vitepress/lib/shared/palette'

import { audit, prepareAxe, shardOf } from '../axe'
import type { Finding } from '../axe'

import { connect } from '../browser'
import { bundleContext, OPEN_CARD, open, PAGES, WIDE } from './bundle'

interface State {
  file: string
  name: string
  reach: (page: Page) => Promise<void>
  scope: string
}

const KICKER_BUTTON = 'button:has(> .kicker)'
const SHARE = process.env.PROSE_AXE_SHARD
const AUDITED = shardOf(PAGES, SHARE)
// The pixel fallback cases outside a table, each run in the one share
// `PROSE_AXE_SHARD` assigns it.
const SOLO = new Set(shardOf(['covered', 'crossing', 'overflowing'], SHARE))
const SANDBOX = (await seedUrl('[rules.align-equals]\nmax-shfit = 4\n', 'x = 1\n'))!.slice(1)

// Sets `style` on a paragraph over a gradient, a ground `axe-core` leaves unresolved.
const onGradient = (style: string): string => `<p style="background: linear-gradient(#fff, #fefefe); ${style}">Text</p>`

const FADED = `<div style="opacity: .25">${onGradient('color: #000')}</div>`
// Texts the pixel fallback reads, each on a ground `axe-core` leaves unresolved,
// the two grays holding 4.44:1 and 4.54:1 on white.
const FALLBACK = [
  { fails: true, html: onGradient('color: #777'), text: 'gray under the floor' },
  { fails: false, html: onGradient('color: #767676'), text: 'gray at the floor' },
  { fails: true, html: FADED, text: 'text at 25% opacity' },
  { fails: true, html: onGradient('-webkit-text-fill-color: #ddd'), text: 'a light text fill' },
  { fails: true, html: '<p style="color: #eee">·</p>', text: 'a light glyph' },
  { fails: false, html: '<p aria-hidden="true" style="color: #eee">·</p>', text: 'a hidden glyph' },
  {
    fails: true,
    html: '<p aria-hidden="true" style="background: linear-gradient(#fff, #fefefe); color: #eee">Text</p>',
    text: 'a hidden word over a gradient'
  },
  {
    fails: false,
    html: '<p aria-hidden="true"><span style="color: #eee">·</span></p>',
    text: 'a glyph inside hidden text'
  },
  {
    fails: true,
    html: `<div style="opacity: .9">${onGradient('color: rgb(0 0 0 / .5)')}</div>`,
    text: 'half-alpha text under a light fade'
  },
  {
    fails: true,
    html:
      '<div style="opacity: .8; background: linear-gradient(#646464, #656565)">' +
      '<p style="color: #000">Text</p></div>',
    text: 'black on a faded gray ground'
  },
  {
    fails: false,
    html:
      '<div style="background: #000">' +
      '<p style="opacity: .5; background: linear-gradient(#fff, #fefefe); color: #000">Text</p></div>',
    text: 'black on a faded white ground over black'
  },
  {
    fails: true,
    html:
      '<div style="background: #000"><div style="opacity: .5; background: #fff">' +
      '<p style="opacity: .5; background: linear-gradient(#fff, #fefefe); color: #000">Text</p></div></div>',
    text: 'black under two fades on a white ground over black'
  },
  {
    fails: true,
    html: `<div style="opacity: .9">${onGradient('color: #000')}${onGradient('color: #767676')}</div>`,
    text: 'gray after black under one fade'
  },
  {
    fails: false,
    html: `${onGradient('color: #767676')}${onGradient('color: #000')}`,
    text: 'multiple opaque elements at or above the floor'
  },
  {
    fails: true,
    html: `${onGradient('color: #000')}${onGradient('color: #777')}`,
    text: 'one failing opaque element batched beside a passing one'
  }
]

// Opens the card the first element `selector` matches, through `act`.
const opensCard =
  (selector: string, act: 'click' | 'hover') =>
  async (page: Page): Promise<void> => {
    await page.locator(selector).first()[act]()
    await page.locator(OPEN_CARD).waitFor()
  }

// Each state a reader opens on a page, reached the way a reader reaches it, and
// the elements it opens, which the audit reads.
const STATES: readonly State[] = [
  {
    file: 'rules/lint/step-narration.html',
    name: 'a glossary card',
    reach: opensCard('.glossary-anchor[role="button"]', 'click'),
    scope: OPEN_CARD
  },
  {
    file: 'index.html',
    name: 'a hovered kicker link',
    reach: page => page.locator('a.kicker').hover(),
    scope: 'a.kicker'
  },
  {
    file: 'sandbox/index.html',
    name: 'a hovered kicker button',
    reach: page => page.locator(KICKER_BUTTON).hover(),
    scope: KICKER_BUTTON
  },
  {
    file: 'rules/lint/step-narration.html',
    name: 'a lint card',
    reach: opensCard('.lint-flag', 'click'),
    scope: OPEN_CARD
  },
  {
    file: SANDBOX,
    name: 'a flag card',
    reach: opensCard('.sandbox-toml-display .lint-flag', 'hover'),
    scope: OPEN_CARD
  },
  {
    file: SANDBOX,
    name: 'a filled configuration display',
    reach: page => page.locator('.sandbox-toml-display .lint-flag').first().waitFor(),
    scope: '.sandbox-toml-display'
  },
  {
    file: 'reference/pipeline-order.html',
    name: 'a rule card',
    reach: opensCard('.pipeline-order-link[data-rule]', 'hover'),
    scope: OPEN_CARD
  },
  {
    file: 'reference/cli.html',
    name: 'a selected and a highlighted listbox row',
    reach: async page => {
      await page.locator('.run-summary-select-trigger').first().click()
      await page.locator('[role="option"][aria-selected="true"]:visible').waitFor()
      const row = page.locator('[role="option"]:not([aria-selected="true"]):visible').first()
      await row.hover()
      await row.and(page.locator('[data-highlighted]')).waitFor()
    },
    scope: '[role="listbox"]:visible'
  },
  {
    file: 'integrations/editor.html',
    name: 'a selected tab',
    reach: async page => {
      const tab = page.locator('[role="tab"]').nth(1)
      await tab.click()
      await tab.and(page.locator('[aria-selected="true"]')).waitFor()
    },
    scope: '[role="tablist"]'
  },
  {
    file: 'index.html',
    name: 'search results highlighting a match',
    reach: async page => {
      await page.locator('.VPNavBarSearchButton').click()
      await page.locator('.VPLocalSearchBox input').fill('align')
      await page.locator('.VPLocalSearchBox mark').first().waitFor()
    },
    scope: '.VPLocalSearchBox mark'
  }
]

const BLACK_GROUND =
  '<div style="background: #000; height: 120px; left: 0; position: fixed; top: 0; width: 300px"></div>'
const WHITE_TEXT =
  '<p id="under" style="background: linear-gradient(transparent, transparent); color: #fff; ' +
  'left: 0; margin: 0; position: fixed; top: 44px">Text</p>'

// Sets a fixed label `left` pixels in, whose outer shadow in `color` covers
// the text `WHITE_TEXT` places.
const shadowOver = (color: string, left: number): string =>
  `<p style="-webkit-text-fill-color: #f5f5f5; background: linear-gradient(#000, #010101); ` +
  `box-shadow: -${left}px 36px currentColor; color: ${color}; font-size: 20px; left: ${left}px; ` +
  'line-height: 1.4; margin: 0; position: fixed; top: 8px">Label</p>'
// Sets a black text on black whose words stand 60px apart, holding a nested
// text `top` pixels below its line that casts a white box shadow and a #888
// text shadow `up` pixels up into the gap, the nested text taking the extra
// declarations `style` lists and sitting inside a span `wrapper` styles.
const shadowsFrom = (top: number, up: number, style = '', wrapper?: string): string => {
  const nested =
    '<span style="background: linear-gradient(#fff, #fefefe); ' +
    `box-shadow: 0 -${up}px #fff; color: #555; left: 48px; position: absolute; ` +
    `text-shadow: 0 -${up}px #888; top: ${top}px${style}">Tx</span>`
  return (
    '<div style="background: #000; height: 40px; left: 0; position: absolute; top: 0; width: 300px"></div>' +
    '<p id="under" style="background: linear-gradient(#000, #000); color: #000; left: 0; margin: 0; ' +
    'position: absolute; top: 0; white-space: nowrap; width: 48px; word-spacing: 60px">Text that runs' +
    (wrapper ? `<span style="${wrapper}">${nested}</span>` : nested) +
    '</p>'
  )
}

// A gray fixed text at 4.44:1 whose right side a passing fixed text covers, on
// a ground the gray would hold 1.9:1 against.
const COVERED =
  '<p id="under" style="background: linear-gradient(#fff, #fefefe); color: #777; ' +
  'left: 0; position: fixed; top: 0">Text that runs under another</p>' +
  '<p id="over" style="background: linear-gradient(#aaa, #a9a9a9); color: #000; ' +
  'left: 80px; position: fixed; top: 0">Text that covers the first</p>'
// A black text running 10px past the right border of its 30px element onto a
// #333 ground, whose line box a passing text meets, the two read in one batch.
const OVERFLOWING =
  '<div style="background: #333; height: 120px; left: 40px; position: absolute; top: 0; width: 8px"></div>' +
  '<p id="under" style="background: linear-gradient(transparent, transparent); color: #000; left: 0; ' +
  'margin: 0; position: absolute; top: 0; white-space: nowrap; width: 30px">Text that runs past its box' +
  '<svg height="1" width="1" style="left: 0; overflow: visible; position: absolute; top: 0">' +
  '<rect fill="#000" height="8" width="8" x="40"/></svg></p>' +
  '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 55px; margin: 0; ' +
  'position: absolute; top: 0">Text over the end of the first</p>'
// Texts the audit reads alone and in a batch with others, each failing at a
// ratio that a capture hiding every text of the batch, or line boxes measured
// off the pixels of their capture, would miss.
const BATCHED = [
  {
    // Two white shadows at 40% over a black one, either alone restoring the
    // #666 ground the text holds 5.74:1 against and both together lightening it.
    expected: '#under at 2.52:1',
    html:
      '<div style="background: #666; height: 120px; left: 0; position: fixed; top: 0; width: 300px"></div>' +
      shadowOver('#000', 80) +
      shadowOver('rgb(255 255 255 / .4)', 160) +
      shadowOver('rgb(255 255 255 / .4)', 240) +
      WHITE_TEXT,
    name: 'a fixed text under two shadows that only together change its ground'
  },
  {
    // A black text whose line box opens 0.6px into the last pixel column of a
    // #333 ground, where its ink holds 1.66:1.
    expected: '#under at 1.66:1',
    html:
      '<div style="background: #333; height: 120px; left: 0; position: fixed; top: 0; width: 11px"></div>' +
      '<p id="under" style="background: linear-gradient(transparent, transparent); color: #000; ' +
      'left: 10.6px; margin: 0; position: fixed; top: 0">Text' +
      '<svg height="1" width="1" style="left: 0; overflow: visible; position: absolute; top: 0">' +
      '<rect fill="#000" height="8" width="10" x="-1"/></svg></p>' +
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 400px; ' +
      'position: fixed; top: 0">Text apart from the first</p>',
    name: 'a fixed text whose line box opens inside a pixel'
  },
  {
    // A black text from an element opening 0.75px into its first pixel column,
    // whose line box ends 0.25px into the one column of a #333 ground.
    expected: '#under at 1.66:1',
    html:
      '<div style="background: #333; height: 120px; left: 40px; position: fixed; top: 0; width: 1px"></div>' +
      '<p id="under" style="background: linear-gradient(transparent, transparent); color: #000; ' +
      'left: 0.75px; margin: 0; position: fixed; text-align: right; top: 0; width: 39.5px">Text' +
      '<svg height="1" width="1" style="left: 0; overflow: visible; position: absolute; top: 0">' +
      '<rect fill="#000" height="8" width="42"/></svg></p>' +
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 400px; ' +
      'position: fixed; top: 0">Text apart from the first</p>',
    name: 'a fixed text whose element opens inside a pixel'
  },
  { expected: '#under at 4.44:1', html: COVERED, name: 'a fixed text another covers' },
  {
    expected: '#under at 1.09:1',
    html:
      BLACK_GROUND +
      '<p id="over" style="background: linear-gradient(#000, #010101); color: #f5f5f5; left: 0; ' +
      'margin: 0; outline: 60px solid currentColor; position: fixed; top: 0">Label</p>' +
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 400px; ' +
      'position: fixed; top: 0">Text apart from both</p>' +
      WHITE_TEXT,
    name: 'the third fixed text over the first one'
  },
  {
    expected: '#under at 0.00:1',
    html:
      '<div id="over" style="background: linear-gradient(#fff, #fefefe); color: #000; ' +
      'left: 0; position: fixed; top: 0">Label' +
      '<svg height="1" width="1" style="display: block; overflow: visible">' +
      '<rect fill="#000" height="40" width="200"/></svg></div>' +
      '<p id="under" style="background: linear-gradient(transparent, transparent); color: #000; ' +
      'left: 0; margin: 0; position: fixed; top: 24px">Text over an SVG</p>',
    name: 'a fixed text over a nested SVG'
  },
  {
    expected: '#under at 1.09:1',
    html:
      '<style>#over::after { color: #f5f5f5; content: "\\2588\\2588\\2588\\2588\\2588\\2588"; ' +
      'font-size: 40px; left: 0; line-height: 1; position: absolute; top: 40px }</style>' +
      BLACK_GROUND +
      '<p id="over" style="background: linear-gradient(#fff, #fefefe); color: #000; ' +
      'left: 0; margin: 0; position: fixed; top: 0">Label</p>' +
      WHITE_TEXT,
    name: 'a fixed text over positioned ::after content'
  },
  {
    expected: '#under at 1.09:1',
    html:
      BLACK_GROUND +
      '<p id="over" style="background: linear-gradient(#fff, #fefefe); color: #000; font-size: 20px; ' +
      'left: 0; line-height: 1.4; margin: 0; position: fixed; text-shadow: 0 36px #f5f5f5; top: 8px">Label</p>' +
      WHITE_TEXT,
    name: 'a fixed text over a text shadow'
  },
  {
    expected: '#under at 1.09:1',
    html:
      BLACK_GROUND +
      '<p id="over" style="background: linear-gradient(#000, #010101); color: #f5f5f5; left: 0; ' +
      'margin: 0; outline: 60px solid currentColor; position: fixed; top: 0">Label</p>' +
      WHITE_TEXT,
    name: 'a fixed text over an outline in its color'
  },
  {
    expected: '#under at 1.09:1',
    html:
      BLACK_GROUND +
      '<p id="over" style="background: linear-gradient(#000, #010101); box-shadow: 0 36px currentColor; ' +
      'color: #f5f5f5; font-size: 20px; left: 0; line-height: 1.4; margin: 0; position: fixed; ' +
      'top: 8px">Label</p>' +
      WHITE_TEXT,
    name: 'a fixed text over an outer shadow in its color'
  },
  {
    // A black text that changes no pixel of its black ground, whose line box
    // ends 0.4px into the pixel column the first glyph of a passing text inks.
    expected: '#under at 0.00:1',
    html:
      '<p id="under" style="background: linear-gradient(#000, #000); color: #000; left: 0; margin: 0; ' +
      'position: absolute; text-align: right; top: 0; width: 40.4px">Text</p>' +
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 40.4px; margin: 0; ' +
      'position: absolute; top: 0">\u2588 beside the first</p>',
    name: 'a text ending inside the pixel column the next text inks'
  },
  {
    // A black text whose line box meets that of a passing white text over a
    // black ground. Its ink covers a #333 mark of the white text, a pixel that
    // hiding both texts leaves black.
    expected: '#under at 1.66:1',
    html:
      '<div style="background: #000; height: 40px; left: 40px; position: absolute; top: 0; ' +
      'width: 100px"></div>' +
      '<p style="background: linear-gradient(transparent, transparent); color: #fff; left: 40px; ' +
      'letter-spacing: 40px; margin: 0; position: absolute; top: 0">&nbsp;T' +
      '<svg height="1" width="1" style="left: 0; overflow: visible; position: absolute; top: 0">' +
      '<rect fill="#333" height="6" width="8" y="2"/></svg></p>' +
      '<p id="under" style="background: linear-gradient(transparent, transparent); color: #000; left: 0; ' +
      'letter-spacing: 10px; margin: 0; position: absolute; top: 0">Text' +
      '<svg height="1" width="1" style="left: 0; overflow: visible; position: absolute; top: 0">' +
      '<rect fill="#000" height="6" width="8" x="40" y="2"/></svg></p>',
    name: 'a text covering the ink of another on a ground its own color'
  },
  {
    // A black text on black whose line runs past its 48px element across a
    // child the audit reads on its own, a #555 text holding 7.46:1 on a white
    // ground padded past every pixel its glyphs ink.
    expected: '#under at 0.00:1',
    html:
      '<div style="background: #000; height: 40px; left: 0; position: absolute; top: 0; width: 300px"></div>' +
      '<p id="under" style="background: linear-gradient(#000, #000); color: #000; left: 0; margin: 0; ' +
      'position: absolute; top: 0; white-space: nowrap; width: 48px">Text that runs past its box' +
      '<span style="background: linear-gradient(#fff, #fefefe); color: #555; left: 80px; ' +
      'padding: 0 4px; position: absolute; top: 0">Text</span></p>',
    name: 'a text whose line crosses a nested text read on its own'
  },
  {
    // The text above with a nested #555 text `axe-core` passes at 7.46:1 on a
    // solid white ground, beside a passing text the batch hides with it.
    expected: '#under at 0.00:1',
    html:
      '<div style="background: #000; height: 40px; left: 0; position: absolute; top: 0; width: 300px"></div>' +
      '<p id="under" style="background: linear-gradient(#000, #000); color: #000; left: 0; margin: 0; ' +
      'position: absolute; top: 0; white-space: nowrap; width: 48px">Text that runs past its box' +
      '<span style="background: #fff; color: #555; left: 80px; padding: 0 4px; position: absolute; ' +
      'top: 0">Text</span></p>' +
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 0; margin: 0; ' +
      'position: absolute; top: 80px">Text apart from both</p>',
    name: 'a text whose line crosses a nested text axe-core passes'
  },
  {
    // A black text on black whose words stand 60px apart, and a nested text
    // 48px below casting a white box shadow and a #888 text shadow into the
    // gap, a shadow that hiding both texts drops from the black text's line.
    expected: '#under at 0.00:1',
    html: shadowsFrom(48, 48),
    name: 'a text under the shadows of a nested text below its line'
  },
  {
    // The text above with the nested text inside an inline span whose
    // `scale` leaves its non-replaced box, and the shadows in it, unscaled.
    expected: '#under at 0.00:1',
    html: shadowsFrom(48, 48, '', 'scale: .25'),
    name: 'a text under the shadows of a nested text in a scaled inline span'
  },
  {
    // The text above with the nested text inside a span `display: contents`
    // drops, whose `scale` leaves the shadows unscaled.
    expected: '#under at 0.00:1',
    html: shadowsFrom(48, 48, '', 'display: contents; scale: .25'),
    name: 'a text under the shadows of a nested text in a scaled span with no box'
  },
  {
    // The text above with the nested text 80px below and stretched 4 times
    // down from its top, each shadow 24px up drawing 96px up on screen.
    expected: '#under at 0.00:1',
    html: shadowsFrom(80, 24, '; transform: scaleY(4); transform-origin: 0 0'),
    name: 'a text under the shadows of a scaled nested text below its line'
  },
  {
    // The scaled text above with its `rotate` undoing the first function of
    // its `transform`, the two composing to the same fourfold stretch.
    expected: '#under at 0.00:1',
    html: shadowsFrom(80, 24, '; rotate: x -90deg; transform: rotateX(90deg) scaleY(4); transform-origin: 0 0'),
    name: 'a text under the shadows of a nested text stretched through two rotations'
  },
  {
    // The overflowing text, read alone from its whole line where an empty
    // positioned `::before` leaves its reach unbounded.
    expected: '#under at 1.66:1',
    html: `<style>#under::before { content: ""; position: absolute }</style>${OVERFLOWING}`,
    name: 'a text past its element drawing a positioned pseudo-element'
  },
  {
    // The overflowing text, left the one text of its batch where the passing
    // text beside it draws an empty positioned `::before`.
    expected: '#under at 1.66:1',
    html: `<style>#under + p::before { content: ""; position: absolute }</style>${OVERFLOWING}`,
    name: 'a text past its element beside one drawing a positioned pseudo-element'
  },
  {
    // A white text on black over the light blocks a passing text draws in a
    // static `::after`, whose `transform` carries them past the passing text's
    // box, blocks that hiding both texts drops from the white text's ground.
    expected: '#under at 1.09:1',
    html:
      '<style>#over::after { color: #f5f5f5; content: "\\2588\\2588\\2588\\2588"; display: block; ' +
      'transform: translateY(34px) scale(2) }</style>' +
      BLACK_GROUND +
      '<p id="over" style="background: linear-gradient(#fff, #fefefe); color: #000; font-size: 20px; ' +
      'left: 0; line-height: 1; margin: 0; position: absolute; top: 8px">Label</p>' +
      '<p id="under" style="background: linear-gradient(transparent, transparent); color: #fff; ' +
      'left: 0; margin: 0; position: absolute; top: 64px">Text</p>',
    name: 'a text over the transformed static pseudo-element of another'
  }
]
// The rows between two pairs of texts, each text's line box meeting its
// partner's, the four read in one batch.
const PAIR_GAP = 400
// Sets two texts `top` pixels down whose line boxes meet.
const crossing = (top: number): string =>
  '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 0; margin: 0; ' +
  `position: absolute; top: ${top}px">Text that runs under another</p>` +
  '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 80px; margin: 0; ' +
  `position: absolute; top: ${top}px">Text that covers the first</p>`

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

const audits = new Map<string, Record<Scheme, Promise<Finding[]>>>()

// Loads the page once in each scheme, the first test to read it starting both
// loads, and holds what each load found for that scheme's test.
const audited = (file: string): Record<Scheme, Promise<Finding[]>> =>
  audits.getOrInsertComputed(file, () =>
    perScheme(async scheme =>
      open(await contexts[scheme], file, async page => {
        await page.waitForFunction(
          dark => document.documentElement.classList.contains('dark') === dark,
          scheme === 'dark'
        )
        await page.evaluate(async () => {
          const transitions = document.getAnimations().filter(animation => animation instanceof CSSTransition)
          await Promise.allSettled(transitions.map(transition => transition.finished))
        })
        return audit(page)
      })
    )
  )

it('finds the built pages', () => {
  expect(PAGES, 'the sweep reads the bundle `mise run site:press` builds').toContain('reference/kit.html')
  expect(AUDITED, 'the share `PROSE_AXE_SHARD` names holds a page').not.toHaveLength(0)
})

it('keeps the audit media settings when another suite connects', async () => {
  await open(await contexts.dark, 'index.html', async page => {
    const peer = await connect('chromium')
    try {
      const matches = await page.evaluate(
        () => matchMedia('(prefers-color-scheme: dark) and (prefers-reduced-motion: reduce)').matches
      )
      expect(matches).toBe(true)
    } finally {
      await peer.close()
    }
  })
})

describe.each(SCHEMES)('the built pages in the %s scheme', scheme => {
  it.concurrent.for(AUDITED)('%s has no axe violations', async (file, { expect }) => {
    await expect(audited(file)[scheme]).resolves.toStrictEqual([])
  })
})

describe.each(SCHEMES)('the opened states in the %s scheme', scheme => {
  it.concurrent.for(shardOf(STATES, SHARE))('$name on $file has no axe violations', async (state, { expect }) => {
    await expect(
      open(await contexts[scheme], state.file, async page => {
        await state.reach(page)
        return audit(page, { scope: state.scope })
      })
    ).resolves.toStrictEqual([])
  })
})

describe('the pixel fallback', () => {
  it.concurrent.for(shardOf(FALLBACK, SHARE))('reads $text as failing: $fails', async ({ fails, html }, { expect }) => {
    const page = await (await contexts.light).newPage()
    try {
      await page.setContent(`<main>${html}</main>`)
      expect((await audit(page, { runOnly: ['color-contrast'] })).length > 0).toBe(fails)
    } finally {
      await page.close()
    }
  })

  it.concurrent.for(shardOf(BATCHED, SHARE))(
    'reads $name at the ratio its own capture holds',
    async ({ expected, html }, { expect }) => {
      const page = await (await contexts.light).newPage()
      try {
        await page.setContent(`<main>${html}</main>`)
        const alone = await audit(page, { runOnly: ['color-contrast'], scope: '#under' })
        expect(alone).toStrictEqual([{ id: 'color-contrast', targets: [expected] }])
        await expect(audit(page, { runOnly: ['color-contrast'] })).resolves.toStrictEqual(alone)
      } finally {
        await page.close()
      }
    }
  )

  it.runIf(SOLO.has('overflowing'))(
    'reads a batched text past its element from a capture of its whole line',
    async () => {
      const page = await (await contexts.light).newPage()
      try {
        await page.setContent(`<main>${OVERFLOWING}</main>`)
        await expect(audit(page, { runOnly: ['color-contrast'] })).resolves.toStrictEqual([
          { id: 'color-contrast', targets: ['#under at 1.66:1'] }
        ])
      } finally {
        await page.close()
      }
    }
  )

  it.runIf(SOLO.has('crossing'))('reads each crossed text from two captures of its own line', async () => {
    const page = await (await contexts.light).newPage()
    try {
      await page.setContent(`<main>${crossing(0)}${crossing(PAIR_GAP)}</main>`)
      const capture = page.screenshot.bind(page)
      const tall: boolean[] = []
      page.screenshot = options => {
        tall.push((options?.clip?.height ?? Infinity) > PAIR_GAP)
        return capture(options)
      }
      await audit(page, { runOnly: ['color-contrast'] })
      expect(tall).toStrictEqual([true, true, ...Array.from({ length: 8 }, () => false)])
    } finally {
      await page.close()
    }
  })

  it.runIf(SOLO.has('covered'))('reads two fixed texts from one capture as drawn and one hiding each', async () => {
    const page = await (await contexts.light).newPage()
    try {
      await page.setContent(`<main>${COVERED}</main>`)
      const capture = page.screenshot.bind(page)
      let captures = 0
      page.screenshot = options => {
        captures++
        return capture(options)
      }
      await audit(page, { runOnly: ['color-contrast'] })
      expect(captures).toBe(3)
    } finally {
      await page.close()
    }
  })
})

import axe from 'axe-core'
import { clampRgb, converter, wcagContrast } from 'culori'
import { JSDOM } from 'jsdom'
import type { BrowserContext, Page } from 'playwright'

import { LEVELS } from '../../site/.vitepress/lib/identity/roles'

export interface Finding {
  id: string
  targets: string[]
}

interface Frame {
  fullPage: boolean
  height: number
  width: number
}

interface Ground {
  ink: string
  opacity: number
  pixels: [string, string][]
}

interface GroundProbe {
  at: number
  batchable: boolean
  ink: string
  lines: LineBox[]
  opacity: number
  pinned: boolean
}

type LineBox = Pick<DOMRectReadOnly, 'height' | 'width' | 'x' | 'y'>

type PixelBox = Record<'bottom' | 'left' | 'right' | 'top', number>

interface Reach {
  runOnly?: string[]
  scope?: string
}

export const AXE_TIMEOUT_MS = 15_000
const BARE = 'data-ground-bare'
const GROUND = 'data-ground'
// The paint a bare element and its descendants drop, each property beside the
// value that drops it.
const HIDDEN_PAINT = {
  '-webkit-text-fill-color': 'transparent',
  color: 'transparent',
  fill: 'transparent',
  stroke: 'transparent',
  'text-decoration-color': 'transparent',
  'text-shadow': 'none'
}
const KEPT = 'data-ground-kept'
const MAX_FULL_PAGE_HEIGHT = 16_000
const TILE_HEIGHT = 12_000
const UNDER = 'data-ground-under'
// The `incomplete` reasons `axe-core` 4.14 gives for a lone character or a glyph
// outside the Basic Multilingual Plane, which reads as decoration where
// `aria-hidden` hides it.
const GLYPH_REASONS = ['nonBmp', 'shortTextContent']
// The `incomplete` reasons `axe-core` 4.14 gives for a contrast it could not
// resolve on text.
const GROUND_REASONS = [
  'bgGradient',
  'bgImage',
  'bgOverlap',
  'elmPartiallyObscured',
  'elmPartiallyObscuring',
  'fgAlpha',
  'imgNode',
  'outsideViewport',
  'pseudoContent',
  ...GLYPH_REASONS
]
const prepared = new WeakSet<BrowserContext>()
const rgb = converter('rgb')
// SC 1.4.3 Contrast (Minimum), https://www.w3.org/TR/WCAG22/#contrast-minimum
const textFloor = Object.fromEntries(LEVELS).text
// Drops the paint of each bare element and its descendants, stopping at a
// descendant the audit reads on its own that is not bare itself.
const captureStyles = `@scope ([${BARE}]) to ([${GROUND}]:not([${BARE}])) {
  :scope, * {
    ${Object.entries(HIDDEN_PAINT)
      .map(([name, value]) => `${name}: ${value} !important;`)
      .join('\n    ')}
    transition: none !important;
  }
}
[${UNDER}="opaque"] {
  opacity    : 1 !important;
  transition : none !important;
}`

let shared: JSDOM | undefined

// Builds the test file's one JSDOM on the first call, with the axe source
// evaluated into it, and gives every later check the same one, each check
// replacing the body the one before it rendered.
function axeDom(): JSDOM {
  if (!shared) {
    shared = new JSDOM('<!DOCTYPE html><body></body>', { runScripts: 'outside-only' })
    shared.window.eval(axe.source)
  }
  return shared
}

// Reads the text color of the element, the opacity it and its ancestors
// multiply to, and each pair of colors the page renders under its ink above the
// baseline, where a descender crossing an underline cannot reach. The element
// is captured once as drawn and once with its text transparent, so a pixel the
// two differ on is one the text covers, and once more with its text still
// transparent and every faded element from it up drawn opaque, giving the color
// the text covers with every fade lifted at each pixel.
async function groundOf(page: Page, at: number): Promise<Ground> {
  const element = page.locator(`[${GROUND}="${at}"]`)
  const { ink, lines, opacity } = await element.evaluate((node, marker) => {
    const style = getComputedStyle(node)
    const frame = node.getBoundingClientRect()
    // Playwright's `enclosingIntRect` starts an element capture at the pixel
    // `Math.floor` gives for each edge in document coordinates plus 0.001, and
    // the lines start from that pixel with the page's scroll offset taken off.
    const left = Math.floor(frame.x + scrollX + 0.001) - scrollX
    const top = Math.floor(frame.y + scrollY + 0.001) - scrollY
    const range = document.createRange()
    const measure = new OffscreenCanvas(1, 1).getContext('2d')!
    const texts = [...node.childNodes].filter(child => child.nodeType === Node.TEXT_NODE && child.textContent?.trim())
    measure.font = style.font
    const { fontBoundingBoxAscent: ascent, fontBoundingBoxDescent: descent } = measure.measureText(
      texts[0]?.textContent ?? ''
    )
    const above = ascent / (ascent + descent)
    let alpha = 1
    for (let ancestor: Element | null = node; ancestor; ancestor = ancestor.parentElement) {
      const own = Number(getComputedStyle(ancestor).opacity)
      alpha *= own
      if (own < 1) ancestor.setAttribute(marker, '')
    }
    return {
      ink: node instanceof SVGElement ? style.fill : style.webkitTextFillColor,
      opacity: alpha,
      lines: texts.flatMap(text => {
        range.selectNodeContents(text)
        return [...range.getClientRects()].map(({ height, width, x, y }) => ({
          height: height * above,
          width,
          x: x - left,
          y: y - top
        }))
      })
    }
  }, UNDER)
  const captured = async (): Promise<string> =>
    (await element.screenshot({ animations: 'disabled', scale: 'css' })).toString('base64')
  const shown = await captured()
  await setBare(page, true, [at])
  const bare = await captured()
  await page.evaluate(marker => {
    document.querySelectorAll(`[${marker}]`).forEach(faded => {
      faded.setAttribute(marker, 'opaque')
    })
  }, UNDER)
  const under = opacity < 1 ? await captured() : bare
  await setBare(page, false, [at])
  await page.evaluate(marker => {
    document.querySelectorAll(`[${marker}]`).forEach(faded => {
      faded.removeAttribute(marker)
    })
  }, UNDER)
  const pixels = await page.evaluate(underInk, { bare, lines, shown, under })
  return { ink, opacity, pixels }
}

// Moves the ground the page renders at each pixel toward the text color by the
// text color's alpha times the opacity, measured from the color the text covers
// with every fade lifted, and returns the lowest ratio any pixel holds, or zero
// for a text that changed no pixel.
function lowestContrast({ ink, opacity, pixels }: Ground): number {
  const text = rgb(ink)
  if (!text || pixels.length === 0) return 0
  const weight = (text.alpha ?? 1) * opacity
  return Math.min(
    ...pixels.map(([bare, under]) => {
      const ground = rgb(bare)!
      const opaque = rgb(under)!
      const shifted = clampRgb({
        b: ground.b + weight * (text.b - opaque.b),
        g: ground.g + weight * (text.g - opaque.g),
        mode: 'rgb',
        r: ground.r + weight * (text.r - opaque.r)
      })
      return wcagContrast(shifted, ground)
    })
  )
}

// Decodes the captures in the page and returns each distinct pair of colors the
// bare and the opaque-group captures hold at a pixel the drawn capture differs
// on, inside the boxes the element's own text spans.
async function underInk({
  bare,
  lines,
  shown,
  under
}: {
  bare: string
  lines: LineBox[]
  shown: string
  under: string
}): Promise<[string, string][]> {
  const color = (image: ImageData, at: number): string => `rgb(${image.data.subarray(at, at + 3).join(' ')})`
  const decode = async (png: string) => {
    const bitmap = await createImageBitmap(new Blob([Uint8Array.fromBase64(png)]))
    const context = new OffscreenCanvas(bitmap.width, bitmap.height).getContext('2d')!
    context.drawImage(bitmap, 0, 0)
    return context.getImageData(0, 0, bitmap.width, bitmap.height)
  }
  const [ground, drawn, beneath] = await Promise.all([decode(bare), decode(shown), decode(under)])
  const colors = new Map<string, [string, string]>()
  for (const { height, width, x, y } of lines) {
    const bottom = Math.min(ground.height, Math.ceil(y + height))
    const right = Math.min(ground.width, Math.ceil(x + width))
    for (let row = Math.max(0, Math.floor(y)); row < bottom; row++) {
      for (let column = Math.max(0, Math.floor(x)); column < right; column++) {
        const at = (row * ground.width + column) * 4
        const inked = ground.data.subarray(at, at + 3).some((channel, index) => channel !== drawn.data[at + index])
        if (!inked) continue
        const pair: [string, string] = [color(ground, at), color(beneath, at)]
        colors.set(pair.join(), pair)
      }
    }
  }
  return [...colors.values()]
}

// Decodes the captures in the page and returns, for each batched item, the
// distinct colors the bare capture `hidden` names holds at the pixels the drawn
// capture differs on inside the item's text line boxes. An item returns `null`
// where one of its line boxes shares a pixel with a line box of another item the
// same bare capture hides, since the ink of the other text may lie under its
// own there, whether or not hiding both changed the pixel.
async function underInkBatch({
  bare,
  groups,
  shown
}: {
  bare: string[]
  groups: { hidden: number; lines: LineBox[] }[]
  shown: string
}): Promise<([string, string][] | null)[]> {
  const color = (image: ImageData, at: number): string => `rgb(${image.data.subarray(at, at + 3).join(' ')})`
  const decode = async (png: string) => {
    const bitmap = await createImageBitmap(new Blob([Uint8Array.fromBase64(png)]))
    const context = new OffscreenCanvas(bitmap.width, bitmap.height).getContext('2d')!
    context.drawImage(bitmap, 0, 0)
    return context.getImageData(0, 0, bitmap.width, bitmap.height)
  }
  const [drawn, ...grounds] = await Promise.all([decode(shown), ...bare.map(decode)])
  const inked = (ground: ImageData, pixel: number): boolean =>
    ground.data.subarray(pixel, pixel + 3).some((channel, index) => channel !== drawn.data[pixel + index])
  const boxes = groups.map(({ lines }, at) =>
    lines.map(({ height, width, x, y }) => ({
      at,
      bottom: Math.min(drawn.height, Math.ceil(y + height)),
      left: Math.max(0, Math.floor(x)),
      right: Math.min(drawn.width, Math.ceil(x + width)),
      top: Math.max(0, Math.floor(y))
    }))
  )
  const together = Map.groupBy(boxes.flat(), box => groups[box.at]!.hidden)
  const overlap = (one: PixelBox, other: PixelBox): boolean =>
    Math.max(one.left, other.left) < Math.min(one.right, other.right) &&
    Math.max(one.top, other.top) < Math.min(one.bottom, other.bottom)
  return groups.map(({ hidden }, at) => {
    const ground = grounds[hidden]!
    const neighbors = together.get(hidden)!.filter(box => box.at !== at)
    if (boxes[at]!.some(box => neighbors.some(other => overlap(box, other)))) return null
    const colors = new Map<string, [string, string]>()
    for (const { bottom, left, right, top } of boxes[at]!) {
      for (let row = top; row < bottom; row++) {
        for (let column = left; column < right; column++) {
          const pixel = (row * ground.width + column) * 4
          if (!inked(ground, pixel)) continue
          const shade = color(ground, pixel)
          colors.set(shade, [shade, shade])
        }
      }
    }
    return [...colors.values()]
  })
}

// Collects text line boxes, computed ink color, ancestor opacity, and batch
// eligibility for every `[data-ground]` element in one page evaluation. An
// element is pinned where it or an ancestor is `position: fixed`, or `sticky`
// on a scrolled page, and its lines are measured from the viewport, where every
// other element's are measured from the document.
function probeGrounds(page: Page, count: number): Promise<{ doc: Frame; items: GroundProbe[]; view: Frame }> {
  return page.evaluate(
    ({ marker, total }) => {
      const measure = new OffscreenCanvas(1, 1).getContext('2d')!
      const range = document.createRange()
      const sx = window.scrollX
      const sy = window.scrollY
      const scrolled = sx !== 0 || sy !== 0
      const { scrollHeight, scrollWidth } = document.documentElement
      const doc = { fullPage: true, height: scrollHeight, width: scrollWidth }
      const view = { fullPage: false, height: window.innerHeight, width: window.innerWidth }
      const items: GroundProbe[] = []
      for (let at = 0; at < total; at++) {
        const node = document.querySelector(`[${marker}="${at}"]`)
        if (!node) continue
        const style = getComputedStyle(node)
        const texts = [...node.childNodes].filter(
          child => child.nodeType === Node.TEXT_NODE && child.textContent?.trim()
        )
        measure.font = style.font
        const { fontBoundingBoxAscent: ascent, fontBoundingBoxDescent: descent } = measure.measureText(
          texts[0]?.textContent ?? ''
        )
        const above = ascent / (ascent + descent)
        const rects = texts.flatMap(text => {
          range.selectNodeContents(text)
          return [...range.getClientRects()].map(({ height, width, x, y }) => ({ height: height * above, width, x, y }))
        })
        let alpha = 1
        let batchable = rects.length > 0
        let pinned = false
        let shifted = false
        for (let ancestor: Element | null = node; ancestor; ancestor = ancestor.parentElement) {
          const ancestorStyle = getComputedStyle(ancestor)
          alpha *= Number(ancestorStyle.opacity)
          if (ancestorStyle.position === 'fixed' || (scrolled && ancestorStyle.position === 'sticky')) pinned = true
          if (ancestor === document.documentElement || ancestor === document.body) continue
          if (ancestor.scrollTop !== 0 || ancestor.scrollLeft !== 0) shifted = true
          if (!batchable) continue
          const clips = [ancestorStyle.overflowX, ancestorStyle.overflowY].some(value => value !== 'visible')
          if (!clips) continue
          const box = ancestor.getBoundingClientRect()
          if (
            rects.some(r => r.x < box.left || r.y < box.top || r.x + r.width > box.right || r.y + r.height > box.bottom)
          ) {
            batchable = false
          }
        }
        const frame = pinned ? view : doc
        const lines = pinned ? rects : rects.map(box => ({ ...box, x: box.x + sx, y: box.y + sy }))
        if (
          lines.some(
            box => box.x < 0 || box.y < 0 || box.x + box.width > frame.width || box.y + box.height > frame.height
          )
        ) {
          batchable = false
        }
        batchable &&= alpha === 1 && (pinned || !shifted)
        items.push({
          at,
          batchable,
          ink: node instanceof SVGElement ? style.fill : style.webkitTextFillColor,
          lines,
          opacity: alpha,
          pinned
        })
      }
      return { doc, items, view }
    },
    { marker: GROUND, total: count }
  )
}

// Drops the paint of each `[data-ground]` element `list` numbers where `hide`
// holds, or draws them again where it does not.
function setBare(page: Page, hide: boolean, list: number[]): Promise<void> {
  const paint = Object.keys(HIDDEN_PAINT)
  return page.evaluate(toggleBare, { bare: BARE, ground: GROUND, hide, kept: KEPT, list, paint })
}

// Marks each element `[ground]` numbers in `list` bare where `hide` holds, first
// pinning on every other `[ground]` element inside one of them the `paint` it
// computes while drawn, which it would otherwise inherit from its bare ancestor
// as dropped. Where `hide` does not hold, lifts the marks and the pins.
function toggleBare({
  bare,
  ground,
  hide,
  kept,
  list,
  paint
}: {
  bare: string
  ground: string
  hide: boolean
  kept: string
  list: number[]
  paint: string[]
}): void {
  const held = list.map(at => document.querySelector(`[${ground}="${at}"]`)).filter(node => node !== null)
  if (!hide) {
    for (const node of held) node.removeAttribute(bare)
    for (const node of document.querySelectorAll(`[${kept}]`)) node.removeAttribute(kept)
    document.querySelector(`style#${kept}`)?.remove()
    return
  }
  const inner = new Set(held.flatMap(node => [...node.querySelectorAll(`[${ground}]`)]))
  const rules = [...inner]
    .filter(node => !held.includes(node))
    .map((node, at) => {
      const style = getComputedStyle(node)
      const values = paint.map(name => `${name}: ${style.getPropertyValue(name)} !important;`)
      node.setAttribute(kept, String(at))
      return `[${kept}="${at}"] { ${values.join(' ')} }`
    })
  const pins = document.createElement('style')
  pins.id = kept
  pins.textContent = rules.join('\n')
  document.head.append(pins)
  for (const node of held) node.setAttribute(bare, '')
}

// Captures one tight clipped band of the frame once as drawn and once for each
// of `parts` with the text of every element in the part transparent, returning
// the `Ground` of each item no other item of its part shares a line box pixel
// with.
async function captureBand(
  page: Page,
  parts: GroundProbe[][],
  { fullPage, height, width }: Frame
): Promise<Map<number, Ground>> {
  const batch = parts.flat()
  const allBoxes = batch.flatMap(item => item.lines)
  const minX = Math.max(0, Math.floor(Math.min(...allBoxes.map(box => box.x))))
  const minY = Math.max(0, Math.floor(Math.min(...allBoxes.map(box => box.y))))
  const maxX = Math.min(width, Math.ceil(Math.max(...allBoxes.map(box => box.x + box.width))))
  const maxY = Math.min(height, Math.ceil(Math.max(...allBoxes.map(box => box.y + box.height))))
  const clip = { height: maxY - minY, width: maxX - minX, x: minX, y: minY }
  const options = { animations: 'disabled' as const, clip, fullPage, scale: 'css' as const }
  const captured = async (): Promise<string> => (await page.screenshot(options)).toString('base64')
  const transparent = async (held: GroundProbe[]): Promise<string> => {
    const list = held.map(item => item.at)
    await setBare(page, true, list)
    const png = await captured()
    await setBare(page, false, list)
    return png
  }
  const shown = await captured()
  const bare = await Array.fromAsync(parts, transparent)
  const groups = parts.flatMap((part, hidden) =>
    part.map(item => ({ hidden, lines: item.lines.map(box => ({ ...box, x: box.x - minX, y: box.y - minY })) }))
  )
  const pixels = await page.evaluate(underInkBatch, { bare, groups, shown })
  return new Map(
    batch.flatMap((item, at) => {
      const held = pixels[at]
      return held ? [[item.at, { ink: item.ink, opacity: item.opacity, pixels: held }]] : []
    })
  )
}

// Reads `batch` from one band capture hiding every text in it, then reads each
// text whose line boxes share a pixel with another's, one at a time, from a band
// over its own line boxes hiding it alone, so every text is read over its whole
// line boxes, past its element's border included.
async function captureBatch(page: Page, batch: GroundProbe[], frame: Frame): Promise<Map<number, Ground>> {
  const grounds = await captureBand(page, [batch], frame)
  for (const crossed of batch.filter(item => !grounds.has(item.at))) {
    for (const [at, ground] of await captureBand(page, [[crossed]], frame)) grounds.set(at, ground)
  }
  return grounds
}

// Runs `axe-core` over the page, or over the elements the Playwright selector
// `scope` matches, limited to the rules `runOnly` names where it names any. A
// text whose contrast `axe-core` leaves unresolved, a glyph `aria-hidden` hides
// aside, fails unless every color the page renders under its ink holds the text
// floor `LEVELS` declares against it, the failure naming the lowest ratio.
export async function audit(page: Page, { runOnly, scope = 'html' }: Reach = {}): Promise<Finding[]> {
  if (!prepared.has(page.context())) await page.addScriptTag({ content: axe.source })
  const options = {
    glyphs: GLYPH_REASONS,
    marker: GROUND,
    only: runOnly ? { runOnly } : {},
    reasons: GROUND_REASONS
  }
  const { findings, unresolved } = await page.locator(scope).evaluateAll(async (nodes, settings) => {
    const engine = (window as unknown as { axe: typeof axe }).axe
    const run = await engine.run(nodes, { ...settings.only, elementRef: true })
    const targets = (results: axe.NodeResult[]) => results.map(node => node.target.join(' '))
    const decoration = (node: axe.NodeResult, reason: string) =>
      settings.glyphs.includes(reason) && Boolean(node.element?.closest('[aria-hidden="true"]'))
    const grounds = (run.incomplete.find(result => result.id === 'color-contrast')?.nodes ?? []).filter(node =>
      node.any.some(({ data }) => settings.reasons.includes(data?.messageKey) && !decoration(node, data.messageKey))
    )
    document.querySelectorAll(`[${settings.marker}]`).forEach(stale => {
      stale.removeAttribute(settings.marker)
    })
    grounds.forEach((node, at) => {
      node.element?.setAttribute(settings.marker, String(at))
    })
    return {
      findings: run.violations.map(result => ({ id: result.id, targets: targets(result.nodes) })),
      unresolved: targets(grounds)
    }
  }, options)
  if (unresolved.length === 0) return findings
  await page.addStyleTag({ content: captureStyles })
  const { doc, items, view } = await probeGrounds(page, unresolved.length)
  const grounds = new Map<number, Ground>()
  const pinned = items.filter(item => item.batchable && item.pinned)
  if (pinned.length >= 2) {
    const alone = pinned.map(item => [item])
    for (const [at, ground] of await captureBand(page, alone, view)) grounds.set(at, ground)
  }
  const opaque = items.filter(item => item.batchable && !item.pinned)
  if (opaque.length >= 2) {
    const minY = Math.min(...opaque.flatMap(item => item.lines.map(box => box.y)))
    const maxY = Math.max(...opaque.flatMap(item => item.lines.map(box => box.y + box.height)))
    if (maxY - minY <= MAX_FULL_PAGE_HEIGHT) {
      for (const [at, ground] of await captureBatch(page, opaque, doc)) grounds.set(at, ground)
    } else {
      const tiles = new Map<number, GroundProbe[]>()
      for (const item of opaque) {
        const top = Math.min(...item.lines.map(box => box.y))
        const bottom = Math.max(...item.lines.map(box => box.y + box.height))
        const tile = Math.floor(top / TILE_HEIGHT)
        if (Math.floor(Math.max(top, bottom - 1) / TILE_HEIGHT) !== tile) continue
        const list = tiles.get(tile) ?? []
        list.push(item)
        tiles.set(tile, list)
      }
      for (const batch of tiles.values()) {
        if (batch.length < 2) continue
        for (const [at, ground] of await captureBatch(page, batch, doc)) grounds.set(at, ground)
      }
    }
  }
  const failed: string[] = []
  for (const [at, target] of unresolved.entries()) {
    const ground = grounds.get(at) ?? (await groundOf(page, at))
    const ratio = lowestContrast(ground)
    if (ratio < textFloor) failed.push(`${target} at ${ratio.toFixed(2)}:1`)
  }
  return failed.length > 0 ? [...findings, { id: 'color-contrast', targets: failed }] : findings
}

export async function expectAccessible(html: string, ignore: readonly string[] = []): Promise<void> {
  const { window } = axeDom()
  window.document.body.innerHTML = html
  const run = await (window as unknown as { axe: typeof axe }).axe.run(window.document.body, {
    rules: {
      'color-contrast': { enabled: false },
      region: { enabled: false }
    }
  })
  // Copies the violations out of the JSDOM realm axe runs in, whose array
  // prototype differs from this realm's and fails a strict compare.
  expect([...run.violations].filter(v => !ignore.includes(v.id))).toStrictEqual([])
}

// Installs `axe-core` once on `context` so pages opened in it skip injecting
// the source per audit.
export async function prepareAxe(context: BrowserContext): Promise<void> {
  await context.addInitScript(axe.source)
  prepared.add(context)
}

export function rendersAccessibly(html: () => string): void {
  it(
    'renders with no axe violations',
    async () => {
      await expectAccessible(html())
    },
    AXE_TIMEOUT_MS
  )
}

// Returns the `k/n` share of `items` that `share`, the value of
// `PROSE_AXE_SHARD`, names, or every item where the variable is unset, failing
// on a value that names no share.
export function shardOf<T>(items: readonly T[], share = '1/1'): T[] {
  const [, at, shares] = /^([1-9]\d*)\/([1-9]\d*)$/.exec(share)?.map(Number) ?? []
  if (!at || !shares || at > shares) {
    throw new Error(`PROSE_AXE_SHARD is "${share}", which names no k/n share with k from 1 to n`)
  }
  return items.filter((_, index) => index % shares === at - 1)
}

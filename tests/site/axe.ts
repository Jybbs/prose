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
  banded: boolean
  bounded: boolean
  ink: string
  lines: LineBox[]
  opacity: number
  pinned: boolean
  reach: LineBox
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
// Marks every element whose contrast `axe-core` read, resolved or not.
const READ = 'data-ground-read'
const TILE_HEIGHT = 12_000
// The computed `display` values of a box CSS Transforms 1 names transformable,
// https://www.w3.org/TR/css-transforms-1/#transformable-element, each
// block-level, atomic inline-level, or a table part.
const TRANSFORMABLE = [
  'block',
  'flex',
  'flow-root',
  'grid',
  'inline-block',
  'inline-flex',
  'inline-grid',
  'inline-table',
  'list-item',
  'table',
  'table-caption',
  'table-cell',
  'table-footer-group',
  'table-header-group',
  'table-row',
  'table-row-group'
]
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
// descendant whose contrast `axe-core` read that is not bare itself.
const captureStyles = `@scope ([${BARE}]) to ([${READ}]:not([${BARE}])) {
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
// where one of its line boxes shares a pixel with the reach of another item the
// same bare capture hides, since the paint hiding the other text drops may lie
// under its own ink there, whether or not hiding both changed the pixel.
async function underInkBatch({
  bare,
  groups,
  shown
}: {
  bare: string[]
  groups: { hidden: number; lines: LineBox[]; reach: LineBox }[]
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
  const pixelBox = ({ height, width, x, y }: LineBox): PixelBox => ({
    bottom: Math.min(drawn.height, Math.ceil(y + height)),
    left: Math.max(0, Math.floor(x)),
    right: Math.min(drawn.width, Math.ceil(x + width)),
    top: Math.max(0, Math.floor(y))
  })
  const boxes = groups.map(({ lines }) => lines.map(pixelBox))
  const reaches = groups.map(({ reach }) => pixelBox(reach))
  const together = Map.groupBy(groups.keys(), at => groups[at]!.hidden)
  const overlap = (one: PixelBox, other: PixelBox): boolean =>
    Math.max(one.left, other.left) < Math.min(one.right, other.right) &&
    Math.max(one.top, other.top) < Math.min(one.bottom, other.bottom)
  return groups.map(({ hidden }, at) => {
    const ground = grounds[hidden]!
    const neighbors = together.get(hidden)!.filter(other => other !== at)
    if (boxes[at]!.some(box => neighbors.some(other => overlap(box, reaches[other]!)))) return null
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

// Collects text line boxes, computed ink color, ancestor opacity, reach, and
// capture eligibility for every `[data-ground]` element in one page evaluation.
// An element is pinned where it or an ancestor is `position: fixed`, or
// `sticky` on a scrolled page, and its lines are measured from the viewport,
// where every other element's are measured from the document. An element is
// banded where a band capture over its whole line boxes reads it. The reach
// bounds the paint hiding the element drops, its own and that of each
// descendant sharing its paint, each box and text grown by the shadows, filter,
// outline, stroke, and underline offset drawn around it, stretched by every
// `transform`, `rotate`, `scale`, and `zoom` from the element up to the root.
// An element is unbounded where it or a descendant sharing its paint draws a
// positioned `::before` or `::after`, or draws past its box under a
// perspective or a preserved 3D space, since no reach the probe measures holds
// that paint.
function probeGrounds(page: Page, count: number): Promise<{ doc: Frame; items: GroundProbe[]; view: Frame }> {
  return page.evaluate(
    ({ marker, read, total, transformable }) => {
      const measure = new OffscreenCanvas(1, 1).getContext('2d')!
      const range = document.createRange()
      const stretches = new Map<Element, number>()
      // The axis each computed `rotate` keyword, or its absence, names.
      const axes: Record<string, string> = { '': '0, 0, 1', x: '1, 0, 0', y: '0, 1, 0', z: '0, 0, 1' }
      // Reads the factor a computed `zoom` or `scale` component names, a
      // percentage as its share of 100.
      const ratio = (value: string): number => Number.parseFloat(value) / (value.endsWith('%') ? 100 : 1)
      // Gives the largest factor `matrix` stretches a length by on screen, the
      // top singular value of the rows mapping a point to the screen's x and y,
      // or `Infinity` for a perspective matrix.
      const largest = ({ m11, m12, m14, m21, m22, m24, m31, m32, m34, m44 }: DOMMatrixReadOnly): number => {
        if (m14 !== 0 || m24 !== 0 || m34 !== 0 || m44 !== 1) return Infinity
        const across = m11 ** 2 + m21 ** 2 + m31 ** 2
        const down = m12 ** 2 + m22 ** 2 + m32 ** 2
        const mixed = m11 * m12 + m21 * m22 + m31 * m32
        return Math.sqrt((across + down) / 2 + Math.hypot((across - down) / 2, mixed))
      }
      // Bounds the factor the `zoom`, `rotate`, `scale`, and `transform` an
      // element sets stretch a length inside it by, the last three composed
      // into one matrix in the order CSS Transforms 2 multiplies them, or
      // `Infinity` where it sets a perspective or preserves a 3D space for its
      // children. A box whose `display` is not in `transformable` takes no
      // factor below 1 from the matrix, since the three leave a non-replaced
      // inline box, or one `display: contents` drops, its own size.
      const ownStretch = (element: Element): number => {
        const { display, perspective, rotate, scale, transform, transformStyle, zoom } = getComputedStyle(element)
        if (perspective !== 'none' || transformStyle === 'preserve-3d') return Infinity
        const turn = rotate.split(' ')
        const angle = turn.pop()
        const [x = '1', y = x, z = '1'] = scale.split(' ')
        const composed = [
          rotate === 'none' ? '' : `rotate3d(${axes[turn.join()] ?? turn.join(', ')}, ${angle})`,
          scale === 'none' ? '' : `scale3d(${[x, y, z].map(ratio).join(', ')})`,
          transform === 'none' ? '' : transform
        ].filter(part => part !== '')
        const stretch = composed.length === 0 ? 1 : largest(new DOMMatrixReadOnly(composed.join(' ')))
        return ratio(zoom) * (transformable.includes(display) ? stretch : Math.max(1, stretch))
      }
      // Bounds the factor a length an element sets grows by on screen, the
      // product of each `ownStretch` from the element up to the root. An SVG
      // element takes the matrix `getScreenCTM` gives in place of its SVG
      // ancestors, since that matrix holds each `viewBox` and SVG transform.
      const stretchOf = (element: Element | null): number => {
        if (!element) return 1
        const known = stretches.get(element)
        if (known !== undefined) return known
        let stretch: number
        if (element instanceof SVGGraphicsElement) {
          let outer: SVGElement = element
          while (outer.ownerSVGElement) outer = outer.ownerSVGElement
          const screen = element.getScreenCTM() ?? new DOMMatrixReadOnly()
          stretch = largest(screen) * ownStretch(outer) * stretchOf(outer.parentElement)
        } else {
          stretch = ownStretch(element) * stretchOf(element.parentElement)
        }
        stretches.set(element, stretch)
        return stretch
      }
      const textRects = (element: Element): DOMRect[] =>
        [...element.childNodes]
          .filter(child => child.nodeType === Node.TEXT_NODE && child.textContent?.trim())
          .flatMap(text => {
            range.selectNodeContents(text)
            return [...range.getClientRects()]
          })
      // Sums every length a computed value names, an upper bound on how far
      // each shadow, filter, outline, or offset it sets draws past its box.
      const extent = (value: string): number =>
        (value.match(/-?[\d.]+px/g) ?? []).reduce((sum, length) => sum + Math.abs(Number.parseFloat(length)), 0)
      const reachOf = (node: Element): { box: LineBox; bounded: boolean } => {
        let [bottom, left, right, top] = [-Infinity, Infinity, -Infinity, Infinity]
        let bounded = true
        const walker = document.createTreeWalker(node, NodeFilter.SHOW_ELEMENT, {
          acceptNode: inner =>
            (inner as Element).hasAttribute(read) ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT
        })
        for (let inner: Node | null = node; inner; inner = walker.nextNode()) {
          const element = inner as Element
          const style = getComputedStyle(element)
          const drawn = [
            style.boxShadow,
            style.filter,
            style.textShadow,
            style.textUnderlineOffset,
            style.outlineStyle === 'none' ? '' : `${style.outlineWidth} ${style.outlineOffset}`,
            element instanceof SVGElement ? style.strokeWidth : ''
          ]
          const past = extent(drawn.join(' '))
          const by = past === 0 ? 0 : past * stretchOf(element)
          if (!Number.isFinite(by)) {
            bounded = false
            continue
          }
          for (const box of [element.getBoundingClientRect(), ...textRects(element)]) {
            bottom = Math.max(bottom, box.bottom + by)
            left = Math.min(left, box.left - by)
            right = Math.max(right, box.right + by)
            top = Math.min(top, box.top - by)
          }
          for (const pseudo of ['::before', '::after']) {
            const { content, position } = getComputedStyle(element, pseudo)
            if (!['none', 'normal'].includes(content) && position !== 'static') bounded = false
          }
        }
        return { bounded, box: { height: bottom - top, width: right - left, x: left, y: top } }
      }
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
        const first = [...node.childNodes].find(child => child.nodeType === Node.TEXT_NODE && child.textContent?.trim())
        measure.font = style.font
        const { fontBoundingBoxAscent: ascent, fontBoundingBoxDescent: descent } = measure.measureText(
          first?.textContent ?? ''
        )
        const above = ascent / (ascent + descent)
        const rects = textRects(node).map(({ height, width, x, y }) => ({ height: height * above, width, x, y }))
        const reach = reachOf(node)
        let alpha = 1
        let banded = rects.length > 0
        let pinned = false
        let shifted = false
        for (let ancestor: Element | null = node; ancestor; ancestor = ancestor.parentElement) {
          const ancestorStyle = getComputedStyle(ancestor)
          alpha *= Number(ancestorStyle.opacity)
          if (ancestorStyle.position === 'fixed' || (scrolled && ancestorStyle.position === 'sticky')) pinned = true
          if (ancestor === document.documentElement || ancestor === document.body) continue
          if (ancestor.scrollTop !== 0 || ancestor.scrollLeft !== 0) shifted = true
          if (!banded) continue
          const clips = [ancestorStyle.overflowX, ancestorStyle.overflowY].some(value => value !== 'visible')
          if (!clips) continue
          const box = ancestor.getBoundingClientRect()
          if (
            rects.some(r => r.x < box.left || r.y < box.top || r.x + r.width > box.right || r.y + r.height > box.bottom)
          ) {
            banded = false
          }
        }
        const frame = pinned ? view : doc
        const place = (box: LineBox): LineBox => (pinned ? box : { ...box, x: box.x + sx, y: box.y + sy })
        const lines = rects.map(place)
        if (
          lines.some(
            box => box.x < 0 || box.y < 0 || box.x + box.width > frame.width || box.y + box.height > frame.height
          )
        ) {
          banded = false
        }
        banded &&= alpha === 1 && (pinned || !shifted)
        items.push({
          at,
          banded,
          bounded: reach.bounded,
          ink: node instanceof SVGElement ? style.fill : style.webkitTextFillColor,
          lines,
          opacity: alpha,
          pinned,
          reach: place(reach.box)
        })
      }
      return { doc, items, view }
    },
    { marker: GROUND, read: READ, total: count, transformable: TRANSFORMABLE }
  )
}

// Drops the paint of each `[data-ground]` element `list` numbers where `hide`
// holds, or draws them again where it does not.
function setBare(page: Page, hide: boolean, list: number[]): Promise<void> {
  const paint = Object.keys(HIDDEN_PAINT)
  return page.evaluate(toggleBare, { bare: BARE, ground: GROUND, hide, kept: KEPT, list, paint, read: READ })
}

// Marks each element `[ground]` numbers in `list` bare where `hide` holds, first
// pinning on every other `[read]` element inside one of them the `paint` it
// computes while drawn, which it would otherwise inherit from its bare ancestor
// as dropped. Where `hide` does not hold, lifts the marks and the pins.
function toggleBare({
  bare,
  ground,
  hide,
  kept,
  list,
  paint,
  read
}: {
  bare: string
  ground: string
  hide: boolean
  kept: string
  list: number[]
  paint: string[]
  read: string
}): void {
  const held = list.map(at => document.querySelector(`[${ground}="${at}"]`)).filter(node => node !== null)
  if (!hide) {
    for (const node of held) node.removeAttribute(bare)
    for (const node of document.querySelectorAll(`[${kept}]`)) node.removeAttribute(kept)
    document.querySelector(`style#${kept}`)?.remove()
    return
  }
  const inner = new Set(held.flatMap(node => [...node.querySelectorAll(`[${read}]`)]))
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
// the `Ground` of each item whose line boxes share no pixel with the reach of
// another item of its part.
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
  const shift = (box: LineBox): LineBox => ({ ...box, x: box.x - minX, y: box.y - minY })
  const groups = parts.flatMap((part, hidden) =>
    part.map(item => ({ hidden, lines: item.lines.map(shift), reach: shift(item.reach) }))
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
// text whose line boxes share a pixel with the reach of another, one at a time,
// from a band over its own line boxes hiding it alone, so every text is read
// over its whole line boxes, past its element's border included.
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
    read: READ,
    reasons: GROUND_REASONS
  }
  const { findings, unresolved } = await page.locator(scope).evaluateAll(async (nodes, settings) => {
    const engine = (window as unknown as { axe: typeof axe }).axe
    const run = await engine.run(nodes, { ...settings.only, elementRef: true })
    const targets = (results: axe.NodeResult[]) => results.map(node => node.target.join(' '))
    const decoration = (node: axe.NodeResult, reason: string) =>
      settings.glyphs.includes(reason) && Boolean(node.element?.closest('[aria-hidden="true"]'))
    const contrast = (results: axe.Result[]) => results.find(result => result.id === 'color-contrast')?.nodes ?? []
    const grounds = contrast(run.incomplete).filter(node =>
      node.any.some(({ data }) => settings.reasons.includes(data?.messageKey) && !decoration(node, data.messageKey))
    )
    document.querySelectorAll(`[${settings.marker}], [${settings.read}]`).forEach(stale => {
      stale.removeAttribute(settings.marker)
      stale.removeAttribute(settings.read)
    })
    for (const node of [run.incomplete, run.passes, run.violations].flatMap(contrast)) {
      node.element?.setAttribute(settings.read, '')
    }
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
  const banded = items.filter(item => item.banded)
  const pinned = banded.filter(item => item.pinned)
  if (pinned.length >= 2) {
    const alone = pinned.map(item => [item])
    for (const [at, ground] of await captureBand(page, alone, view)) grounds.set(at, ground)
  }
  const opaque = banded.filter(item => item.bounded && !item.pinned)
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
  for (const item of banded.filter(({ at }) => !grounds.has(at))) {
    const frame = item.pinned ? view : doc
    for (const [at, ground] of await captureBand(page, [[item]], frame)) grounds.set(at, ground)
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

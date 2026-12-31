import axe from 'axe-core'
import { clampRgb, converter, wcagContrast } from 'culori'
import { JSDOM } from 'jsdom'
import type { BrowserContext, Page } from 'playwright'

import { LEVELS } from '../../site/.vitepress/lib/identity/roles'

interface Clip {
  height: number
  width: number
  x: number
  y: number
}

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
  // Holds where a line of a text in a scroll container changed no pixel as
  // drawn or redrawn in either of `REDRAWN`, so something covers the line
  // there, and `pixels` holds the pairs the other lines of the text read.
  covered?: boolean
  // Holds where a line of a text in a scroll container changed no pixel as
  // drawn and changes one redrawn in each of `REDRAWN`, so the line shows
  // there in the color of its ground.
  matched?: boolean
}

interface GroundProbe {
  at: number
  banded: boolean
  bounded: boolean
  frame: Frame
  ink: string
  lines: LineBox[]
  opacity: number
  ports: Scrollport[]
  reach: LineBox
  scrollable: PixelBox
  visible: PixelBox
}

interface LineBox {
  height: number
  quad?: LineQuad
  width: number
  x: number
  y: number
}

interface LineQuad {
  ox: number
  oy: number
  ux: number
  uy: number
  vx: number
  vy: number
}

type PixelBox = Record<'bottom' | 'left' | 'right' | 'top', number>

interface Reach {
  runOnly?: string[]
  scope?: string
}

interface Scrollport {
  box: PixelBox
  depth: number
  scaleX: number
  scaleY: number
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
const MAX_BAND_HEIGHT = 16_000
const PSEUDOS = ['::before', '::after']
// Marks every element whose contrast `axe-core` read, resolved or not.
const READ = 'data-ground-read'
// The two fills a text that changed no pixel is redrawn in, which differ at
// every pixel its glyphs reach on any ground.
const REDRAWN = ['black', 'white']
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
// descendant whose contrast `axe-core` read that is not bare itself. A bare
// element whose mark names one of `REDRAWN` keeps its own text, drawn in that
// fill.
const captureStyles = `@scope ([${BARE}]) to ([${READ}]:not([${BARE}])) {
  :scope, * {
    ${Object.entries(HIDDEN_PAINT)
      .map(([name, value]) => `${name}: ${value} !important;`)
      .join('\n    ')}
    transition: none !important;
  }
  ${REDRAWN.map(
    fill => `:scope[${BARE}="${fill}"] { -webkit-text-fill-color: ${fill} !important; fill: ${fill} !important; }`
  ).join('\n  ')}
}
[${UNDER}="opaque"] {
  opacity         : 1 !important;
  transform-style : flat !important;
  transition      : none !important;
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

// The frame and the quad must overlap on each edge normal. The rectangle
// intersection checks the frame's axes, leaving the two normals of the quad.
function clipLine(line: LineBox, box: PixelBox): LineBox | undefined {
  const x = Math.max(line.x, box.left)
  const y = Math.max(line.y, box.top)
  const width = Math.min(line.x + line.width, box.right) - x
  const height = Math.min(line.y + line.height, box.bottom) - y
  if (width < 1e-3 || height < 1e-3) return
  if (line.quad) {
    const { ox, oy, ux, uy, vx, vy } = line.quad
    const dx = 2 * (x - ox) + width - ux - vx
    const dy = 2 * (y - oy) + height - uy - vy
    const area = Math.abs(ux * vy - uy * vx)
    const separated = (a: number, b: number) =>
      Math.abs(dx * b - dy * a) >= area + width * Math.abs(b) + height * Math.abs(a)
    if (separated(ux, uy) || separated(vx, vy)) return
  }
  return { ...line, height, width, x, y }
}

// Keeps the strips of the line outside the captured rectangle. The side
// strips span its height, and the top and bottom span the whole line.
function uncaptured(line: LineBox, box: PixelBox): LineBox[] {
  const { bottom, left, right, top } = box
  return [
    { bottom: top, left: -Infinity, right: Infinity, top: -Infinity },
    { bottom, left: -Infinity, right: left, top },
    { bottom, left: right, right: Infinity, top },
    { bottom: Infinity, left: -Infinity, right: Infinity, top: bottom }
  ]
    .map(strip => clipLine(line, strip))
    .filter(part => part !== undefined)
}

// Reads the text color of the element, the opacity it and its ancestors
// multiply to, and each pair of colors the page renders under its ink above the
// baseline, where a descender crossing an underline cannot reach. The capture
// clips the page to the element's visible text line boxes so visible overflow
// past the element's box stays included, stepping through scrollable containers
// so every scrollable line is read, captured once as drawn, once with its text
// transparent, and once more with every faded element from it up drawn opaque.
// Where a line of a text in a scroll container changes no pixel, the capture is
// taken twice more with the text redrawn in each of `REDRAWN`, and the reading
// is `matched` where that line differs between the two. Where the line is the
// same in both, the reading is `covered` and ends on the pairs read up to it.
async function groundOf(page: Page, probe: GroundProbe): Promise<Ground> {
  const { at, ink, opacity } = probe
  const element = page.locator(`[${GROUND}="${at}"]`)
  const scrollState = await element.evaluate((node, marker) => {
    const ancestors: { left: number; top: number }[] = []
    for (let ancestor: Element | null = node; ancestor; ancestor = ancestor.parentElement) {
      if (Number(getComputedStyle(ancestor).opacity) < 1) ancestor.setAttribute(marker, '')
      if (ancestor === document.documentElement || ancestor === document.body) continue
      ancestors.push({ left: ancestor.scrollLeft, top: ancestor.scrollTop })
    }
    return { ancestors, windowX: window.scrollX, windowY: window.scrollY }
  }, UNDER)
  const reveal = (ports: Scrollport[], target: LineBox) =>
    element.evaluate(
      (node, { box, views }) => {
        const ancestors: Element[] = []
        for (let ancestor: Element | null = node; ancestor; ancestor = ancestor.parentElement) ancestors.push(ancestor)
        // Round toward the start of the fragment so a fractional offset cannot
        // leave a gap between consecutive captures.
        const delta = (start: number, size: number, low: number, high: number, scale: number): number =>
          scale && (start < low || start + size > high)
            ? Math.sign(scale) * Math.floor((start - low) / Math.abs(scale))
            : 0
        let { x, y } = box
        let moved = false
        for (const { box: view, depth, scaleX, scaleY } of views) {
          const container = depth < 0 ? window : ancestors[depth]!
          const left = () => (container instanceof Element ? container.scrollLeft : container.scrollX)
          const top = () => (container instanceof Element ? container.scrollTop : container.scrollY)
          const beforeX = left()
          const beforeY = top()
          const dx = delta(x, box.width, view.left, view.right, scaleX)
          const dy = delta(y, box.height, view.top, view.bottom, scaleY)
          if (!dx && !dy) continue
          container.scrollTo({ behavior: 'instant', left: beforeX + dx, top: beforeY + dy })
          const shiftX = (left() - beforeX) * scaleX
          const shiftY = (top() - beforeY) * scaleY
          x -= shiftX
          y -= shiftY
          if (shiftX || shiftY) moved = true
        }
        return moved
      },
      { box: target, views: ports }
    )
  let bared = false
  let scrolled = false
  const captureLines = async (
    lines: LineBox[],
    frame: Frame
  ): Promise<Pick<Ground, 'covered' | 'matched' | 'pixels'>> => {
    const clip = clipOf(lines, frame)
    if (!clip) return { pixels: [] }
    const captured = (): Promise<string> => capture(page, clip, frame.fullPage)
    const redrawn = async (fill: string): Promise<string> => {
      await setBare(page, true, [at], fill)
      bared = true
      const drawn = await captured()
      await setBare(page, false, [at])
      bared = false
      return drawn
    }
    const shown = await captured()
    await setBare(page, true, [at])
    bared = true
    const bare = await captured()
    let under = bare
    if (opacity < 1) {
      await page.evaluate(marker => {
        document.querySelectorAll(`[${marker}]`).forEach(faded => {
          faded.setAttribute(marker, 'opaque')
        })
      }, UNDER)
      under = await captured()
      await page.evaluate(marker => {
        document.querySelectorAll(`[${marker}]`).forEach(faded => {
          faded.setAttribute(marker, '')
        })
      }, UNDER)
    }
    await setBare(page, false, [at])
    bared = false
    const captures = under === bare ? [bare] : [bare, under]
    const shifted = lines.map(box => shiftLine(box, -clip.x, -clip.y))
    const groups = [{ hidden: 0, lines: shifted, under: captures.length - 1 }]
    const [read] = await page.evaluate(underInk, { bare: captures, groups, shown })
    const { blank, pairs } = read!
    if (blank.length === 0) return { pixels: pairs }
    if (!contained(probe)) return { pixels: [] }
    const [black, white] = await Array.fromAsync(REDRAWN, redrawn)
    const [lit] = await page.evaluate(underInk, {
      bare: [black!],
      groups: [{ hidden: 0, lines: shifted }],
      shown: white!
    })
    return blank.some(index => !lit!.blank.includes(index))
      ? { matched: true, pixels: [] }
      : { covered: true, pixels: pairs }
  }
  try {
    let state = probe
    // Keep uncovered portions relative to each line's origin. Scrolling can
    // move that origin and switch the capture from the document to the viewport.
    const pending = probe.lines.map(line => {
      const part = clipLine(line, probe.scrollable)
      return part ? [shiftLine(part, -line.x, -line.y)] : []
    })
    const allPixels = new Map<string, [string, string]>()
    let target = -1
    for (;;) {
      const batch: { index: number; line: LineBox; rest: LineBox[] }[] = []
      for (const [index, parts] of pending.entries()) {
        if (parts.length === 0) continue
        const raw = state.lines[index]
        if (!raw) return { ink, opacity, pixels: [] }
        const line = clipLine(raw, state.visible)
        if (!line) continue
        const box = {
          bottom: line.y + line.height - raw.y,
          left: line.x - raw.x,
          right: line.x + line.width - raw.x,
          top: line.y - raw.y
        }
        if (!parts.some(part => clipLine(part, box))) continue
        const rest = parts.flatMap(part => uncaptured(part, box))
        if (rest.length === 0 || index === target) batch.push({ index, line, rest })
      }
      if (target >= 0 && !batch.map(item => item.index).includes(target)) return { ink, opacity, pixels: [] }
      if (batch.length > 0) {
        const read = await captureLines(
          batch.map(item => item.line),
          state.frame
        )
        if (read.pixels.length === 0 && !read.covered) return { ink, opacity, ...read }
        for (const pair of read.pixels) allPixels.set(pair.join(), pair)
        if (read.covered) return { covered: true, ink, opacity, pixels: [...allPixels.values()] }
        for (const { index, rest } of batch) pending[index] = rest
      }
      target = pending.findIndex(parts => parts.length > 0)
      if (target < 0) break
      const origin = state.lines[target]!
      const next = shiftLine(pending[target]![0]!, origin.x, origin.y)
      if (await reveal(state.ports, next)) {
        scrolled = true
        state = (await probeGrounds(page, 1, at)).items[0]!
      }
    }
    return { ink, opacity, pixels: [...allPixels.values()] }
  } finally {
    if (bared) await setBare(page, false, [at])
    await page.evaluate(marker => {
      document.querySelectorAll(`[${marker}]`).forEach(faded => {
        faded.removeAttribute(marker)
      })
    }, UNDER)
    if (scrolled) {
      await element.evaluate((node, saved) => {
        let index = 0
        for (let ancestor: Element | null = node; ancestor; ancestor = ancestor.parentElement) {
          if (ancestor === document.documentElement || ancestor === document.body) continue
          const prior = saved.ancestors[index++]
          if (prior) ancestor.scrollTo({ behavior: 'instant', left: prior.left, top: prior.top })
        }
        window.scrollTo({ behavior: 'instant', left: saved.windowX, top: saved.windowY })
      }, scrollState)
    }
  }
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

// Decodes the captures in the page and returns, for each group, each distinct
// pair of colors the bare capture `hidden` names and the opaque-group capture
// `under` names hold at a pixel the drawn capture differs on, inside the group's
// text line boxes, `under` defaulting to `hidden`. A group's `blank` numbers
// each line whose own pixels the drawn capture never changes.
async function underInk({
  bare,
  groups,
  shown
}: {
  bare: string[]
  groups: { hidden: number; lines: LineBox[]; under?: number }[]
  shown: string
}): Promise<{ blank: number[]; pairs: [string, string][] }[]> {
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
  const inQuad = ({ ox, oy, ux, uy, vx, vy }: LineQuad, px: number, py: number, inclusive: boolean): boolean => {
    const det = ux * vy - uy * vx
    if (det === 0) return false
    const dx = px - ox
    const dy = py - oy
    const s = (dx * vy - dy * vx) / det
    const t = (ux * dy - uy * dx) / det
    return inclusive ? s >= 0 && s <= 1 && t >= 0 && t <= 1 : s >= 0 && s < 1 && t >= 0 && t < 1
  }
  const inLine = (line: LineBox, px: number, py: number): boolean => {
    if (px < line.x || px >= line.x + line.width || py < line.y || py >= line.y + line.height) return false
    return line.quad ? inQuad(line.quad, px, py, false) : true
  }
  return groups.map(({ hidden, lines, under = hidden }) => {
    const ground = grounds[hidden]!
    const beneath = grounds[under]!
    const blank: number[] = []
    const colors = new Map<string, [string, string]>()
    for (const [index, { height, quad, width, x, y }] of lines.entries()) {
      const bottom = Math.min(ground.height, Math.ceil(y + height))
      const right = Math.min(ground.width, Math.ceil(x + width))
      let changed = false
      for (let row = Math.max(0, Math.floor(y)); row < bottom; row++) {
        for (let column = Math.max(0, Math.floor(x)); column < right; column++) {
          if (quad && !inQuad(quad, column + 0.5, row + 0.5, true)) continue
          const pixel = (row * ground.width + column) * 4
          if (!inked(ground, pixel)) continue
          const pair: [string, string] = [color(ground, pixel), color(beneath, pixel)]
          colors.set(pair.join(), pair)
          if (
            !changed &&
            !lines.some((other, otherIndex) => otherIndex !== index && inLine(other, column + 0.5, row + 0.5))
          ) {
            changed = true
          }
        }
      }
      if (!changed) blank.push(index)
    }
    return { blank, pairs: [...colors.values()] }
  })
}

// Collects text line boxes, computed ink color, ancestor opacity, reach, and
// capture eligibility for every `[data-ground]` element in one page evaluation.
// An element is pinned where it or an ancestor is `position: fixed`, or
// `sticky` on a scrolled page, and its lines are measured from the viewport,
// as are lines in a scrolled container. Other lines are measured from the
// document. A band can include an element when the capture covers all of
// its line boxes. The reach bounds the paint hidden with the element and each
// descendant sharing its paint, each box and text grown by the shadows, filter,
// outline, stroke, underline offset, and text decoration thickness drawn around
// it, stretched by every `transform`, `rotate`, `scale`, and `zoom` from the
// element up to the root.
// A `::before` or `::after` stays drawn while its element is hidden, so it adds
// no reach. An element is unbounded where it or a descendant sharing its paint
// draws a decoration of uncertain extent or across an in-flow `::before` or
// `::after`, or draws past its box under a perspective or a preserved 3D space.
function probeGrounds(
  page: Page,
  count: number,
  offset = 0
): Promise<{ doc: Frame; items: GroundProbe[]; view: Frame }> {
  return page.evaluate(
    ({ firstIndex, marker, pseudos, read, total, transformable }) => {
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
      // Composes the `rotate`, `scale`, and `transform` an element sets into
      // one matrix in the order CSS Transforms 2 multiplies them, returning
      // `null` where it sets none of the three.
      const composedMatrix = ({ rotate, scale, transform }: CSSStyleDeclaration): DOMMatrixReadOnly | null => {
        const turn = rotate.split(' ')
        const angle = turn.pop()
        const [x = '1', y = x, z = '1'] = scale.split(' ')
        const composed = [
          rotate === 'none' ? '' : `rotate3d(${axes[turn.join()] ?? turn.join(', ')}, ${angle})`,
          scale === 'none' ? '' : `scale3d(${[x, y, z].map(ratio).join(', ')})`,
          transform === 'none' ? '' : transform
        ].filter(part => part !== '')
        return composed.length === 0 ? null : new DOMMatrixReadOnly(composed.join(' '))
      }
      // Bounds the factor the `zoom` and the `composedMatrix` an element sets
      // stretch a length inside it by, or `Infinity` where it sets a
      // perspective or preserves a 3D space for its children. A box whose
      // `display` is not in `transformable` takes no factor below 1 from the
      // matrix, since `rotate`, `scale`, and `transform` leave a non-replaced
      // inline box, or one `display: contents` drops, its own size.
      const ownStretch = (element: Element): number => {
        const style = getComputedStyle(element)
        const { display, perspective, zoom } = style
        if (perspective !== 'none' || preservesDepth(style)) return Infinity
        const matrix = composedMatrix(style)
        const stretch = matrix ? largest(matrix) : 1
        return ratio(zoom) * (transformable.includes(display) ? stretch : Math.max(1, stretch))
      }
      // Bounds the factor a length an element sets grows by on screen, the
      // product of each `ownStretch` from the element up to the root. An SVG
      // element takes the matrix `getScreenCTM` gives in place of its SVG
      // ancestors, since that matrix holds each `viewBox` and SVG transform.
      // Scaling down an ancestor outside the SVG already shrinks the screen
      // matrix, so applying that scale again would understate the stroke.
      const outerStretch = (element: SVGElement): number => {
        let outer: SVGElement = element
        while (outer.ownerSVGElement) outer = outer.ownerSVGElement
        return ownStretch(outer) * stretchOf(outer.parentElement)
      }
      const stretchOf = (element: Element | null): number => {
        if (!element) return 1
        const known = stretches.get(element)
        if (known !== undefined) return known
        let stretch: number
        if (element instanceof SVGGraphicsElement) {
          // Chromium gives an `SVGMatrix`, which holds `a` through `f` and none
          // of the `m11` through `m44` entries `largest` reads.
          const screen = DOMMatrixReadOnly.fromMatrix(element.getScreenCTM() ?? undefined)
          const ancestor = outerStretch(element)
          stretch = Number.isFinite(ancestor) ? largest(screen) * Math.max(1, ancestor) : Infinity
        } else {
          stretch = ownStretch(element) * stretchOf(element.parentElement)
        }
        stretches.set(element, stretch)
        return stretch
      }
      const nonBreakingSpace = /[\u00A0\u1680\u2000-\u200A\u202F\u205F\u3000]/
      // Checks whether `other` spans `rect` on one line of text, its bounds
      // holding those of `rect` and the two centers lying less than half a
      // pixel apart across `run`, the direction the line runs on screen.
      const inside = (rect: DOMRect, other: DOMRect, run: DOMPointReadOnly): boolean => {
        const held =
          rect.left >= other.left && rect.right <= other.right && rect.top >= other.top && rect.bottom <= other.bottom
        const dx = rect.left + rect.right - other.left - other.right
        const dy = rect.top + rect.bottom - other.top - other.bottom
        return held && Math.abs(dx * run.y - dy * run.x) < Math.hypot(run.x, run.y)
      }
      // Gives the direction a line of text runs on screen under `matrix`, or
      // under no transform where there is none, the x axis of a horizontal
      // writing mode and the y axis of a vertical one.
      const runOf = (matrix: DOMMatrixReadOnly | null, { writingMode }: CSSStyleDeclaration): DOMPointReadOnly => {
        const { a, b, c, d } = matrix ?? new DOMMatrixReadOnly()
        return writingMode === 'horizontal-tb' ? new DOMPointReadOnly(a, b) : new DOMPointReadOnly(c, d)
      }
      // Chromium gives a run that `text-overflow: ellipsis` cuts short two
      // client rects on its one line, the whole run and the part ahead of the
      // ellipsis, so a rect is dropped where another rect of the same range
      // spans it on that line, the first of two equal rects staying. A wrapped
      // line stays, whose bounds a skew or a rotation can set inside those of
      // another line and whose center never lies along that line.
      const pushRange = (text: ChildNode, start: number, end: number, into: DOMRect[], run: DOMPointReadOnly): void => {
        range.setStart(text, start)
        range.setEnd(text, end)
        const rects = [...range.getClientRects()].filter(rect => rect.width > 0 && rect.height > 0)
        const outer = (rect: DOMRect, index: number): boolean =>
          rects.every(
            (other, at) => at === index || !inside(rect, other, run) || (inside(other, rect, run) && at > index)
          )
        into.push(...rects.filter(outer))
      }
      const isPlanar = (matrix: DOMMatrixReadOnly): boolean =>
        Math.abs(matrix.m14) < 1e-6 && Math.abs(matrix.m24) < 1e-6 && matrix.m44 > 1e-6 && Number.isFinite(matrix.m44)
      const flatten = (matrix: DOMMatrixReadOnly): DOMMatrixReadOnly => {
        const w = matrix.m44
        return new DOMMatrixReadOnly([
          matrix.m11 / w,
          matrix.m12 / w,
          matrix.m21 / w,
          matrix.m22 / w,
          matrix.m41 / w,
          matrix.m42 / w
        ])
      }
      const ownMatrix = (elementStyle: CSSStyleDeclaration): DOMMatrixReadOnly => {
        let matrix = new DOMMatrixReadOnly()
        const factor = ratio(elementStyle.zoom)
        if (factor !== 1) matrix = matrix.scale(factor, factor)
        const composed = transformable.includes(elementStyle.display) ? composedMatrix(elementStyle) : null
        return composed ? matrix.multiply(composed) : matrix
      }
      // CSS Transforms 2, https://www.w3.org/TR/css-transforms-2/#grouping-property-values
      // Grouping forces a flat used value even when the computed value
      // remains preserve-3d.
      function preservesDepth(style: CSSStyleDeclaration): boolean {
        return (
          style.transformStyle === 'preserve-3d' &&
          [style.overflowX, style.overflowY].every(value => value === 'visible' || value === 'clip') &&
          Number(style.opacity) === 1 &&
          style.filter === 'none' &&
          style.clip === 'auto' &&
          style.clipPath === 'none' &&
          style.isolation !== 'isolate' &&
          style.maskImage === 'none' &&
          ![style.getPropertyValue('mask-border-source'), style.getPropertyValue('-webkit-mask-box-image-source')].some(
            value => value && value !== 'none'
          ) &&
          style.mixBlendMode === 'normal' &&
          !/\b(?:paint|strict|content)\b/.test(style.contain) &&
          style.contentVisibility === 'visible'
        )
      }
      const linearMatrix = (element: Element): DOMMatrixReadOnly | null => {
        if (element instanceof SVGGraphicsElement) {
          const ctm = element.getScreenCTM()
          return ctm ? DOMMatrixReadOnly.fromMatrix(ctm) : null
        }
        let matrix = new DOMMatrixReadOnly()
        for (let ancestor: Element | null = element; ancestor; ancestor = ancestor.parentElement) {
          const ancestorStyle = getComputedStyle(ancestor)
          if (ancestor !== element) {
            if (ancestorStyle.perspective !== 'none') {
              const depth = Number.parseFloat(ancestorStyle.perspective)
              if (Number.isFinite(depth) && depth > 0) {
                matrix = new DOMMatrixReadOnly(`perspective(${depth}px)`).multiply(matrix)
              } else if (Math.abs(matrix.m13) > 1e-6 || Math.abs(matrix.m23) > 1e-6 || Math.abs(matrix.m43) > 1e-6) {
                return null
              }
            }
            if (!isPlanar(matrix)) return null
            if (!preservesDepth(ancestorStyle)) matrix = flatten(matrix)
          }
          matrix = ownMatrix(ancestorStyle).multiply(matrix)
          if (!isPlanar(matrix)) return null
        }
        return flatten(matrix)
      }
      const toLineBox = (
        rect: DOMRect,
        above: number,
        fontHeight: number,
        matrix: DOMMatrixReadOnly | null
      ): LineBox => {
        if (!matrix) return { height: rect.height * above, width: rect.width, x: rect.x, y: rect.y }
        const { m11: a, m12: b, m21: c, m22: d } = matrix
        const area = a * d - b * c
        const axisAligned = Math.abs(b) < 1e-6 && Math.abs(c) < 1e-6 && d > 0
        if (axisAligned || Math.abs(area) < 1e-6) {
          return { height: rect.height * above, width: rect.width, x: rect.x, y: rect.y }
        }
        const absA = Math.abs(a)
        const absB = Math.abs(b)
        const absC = Math.abs(c)
        const absD = Math.abs(d)
        const det = absA * absD - absB * absC
        const scale = absA * absD + absB * absC
        let localW: number
        let localH: number
        if (Math.abs(det) > 1e-3 * scale) {
          localW = (absD * rect.width - absC * rect.height) / det
          localH = (absA * rect.height - absB * rect.width) / det
        } else {
          const maxH = Math.min(absC > 0 ? rect.width / absC : Infinity, absD > 0 ? rect.height / absD : Infinity)
          localH = fontHeight > 0 ? Math.min(fontHeight, maxH) : maxH / 2
          const wFromX = absA > 1e-6 ? (rect.width - absC * localH) / absA : 0
          const wFromY = absB > 1e-6 ? (rect.height - absD * localH) / absB : 0
          localW = absA >= absB ? wFromX : wFromY
        }
        if (!(localW > 0 && localH > 0)) {
          return { height: rect.height * above, width: rect.width, x: rect.x, y: rect.y }
        }
        const cx = rect.x + rect.width / 2
        const cy = rect.y + rect.height / 2
        const ox = cx - 0.5 * (a * localW + c * localH)
        const oy = cy - 0.5 * (b * localW + d * localH)
        const ux = a * localW
        const uy = b * localW
        const vx = c * localH * above
        const vy = d * localH * above
        const xs = [ox, ox + ux, ox + vx, ox + ux + vx]
        const ys = [oy, oy + uy, oy + vy, oy + uy + vy]
        const minX = Math.min(...xs)
        const minY = Math.min(...ys)
        return {
          height: Math.max(...ys) - minY,
          quad: { ox, oy, ux, uy, vx, vy },
          width: Math.max(...xs) - minX,
          x: minX,
          y: minY
        }
      }
      // Lists the client rects of the text `element` holds directly, one for
      // each line under `matrix`, the transform `linearMatrix` gives the
      // element. A caller that only bounds the rects passes none, since a rect
      // another one spans widens no bound.
      const textRects = (
        element: Element,
        style: CSSStyleDeclaration,
        matrix: DOMMatrixReadOnly | null = null
      ): DOMRect[] => {
        const run = runOf(matrix, style)
        const splitWords = style.whiteSpace === 'break-spaces'
        return [...element.childNodes]
          .filter(child => child.nodeType === Node.TEXT_NODE && child.textContent?.trim())
          .flatMap(text => {
            const raw = text.textContent ?? ''
            const rects: DOMRect[] = []
            for (const line of raw.matchAll(/[^\r\n]+/g)) {
              const segment = line[0]
              const lead = segment.search(/\S/)
              if (lead === -1) continue
              const lineIndex = line.index ?? 0
              if (splitWords || nonBreakingSpace.test(segment)) {
                for (const word of segment.matchAll(/\S+/g)) {
                  const wordIndex = word.index ?? 0
                  pushRange(text, lineIndex + wordIndex, lineIndex + wordIndex + word[0].length, rects, run)
                }
                continue
              }
              pushRange(text, lineIndex + lead, lineIndex + segment.replace(/\s+$/, '').length, rects, run)
            }
            return rects
          })
      }
      // Sums every length a computed value names, an upper bound on how far
      // each shadow, filter, outline, or offset it sets draws past its box.
      const extent = (value: string): number =>
        (value.match(/-?[\d.]+px/g) ?? []).reduce((sum, length) => sum + Math.abs(Number.parseFloat(length)), 0)
      // Resolves an SVG `stroke-width`, turning percentages into lengths
      // against the normalized viewport diagonal `sqrt((w^2 + h^2) / 2)` per
      // SVG 2.
      const strokeWidth = (element: SVGElement, style: CSSStyleDeclaration): number => {
        const value = style.strokeWidth
        const px = extent(value)
        const percent = (value.match(/-?[\d.]+%/g) ?? []).reduce(
          (sum, part) => sum + Math.abs(Number.parseFloat(part)),
          0
        )
        if (percent === 0) return px
        const viewport =
          element.viewportElement ?? (element instanceof SVGSVGElement ? element : element.ownerSVGElement)
        if (!viewport) return Infinity
        const viewBox = viewport instanceof SVGSVGElement ? viewport.viewBox.baseVal : null
        const viewBoxDiag =
          viewBox && viewBox.width > 0 && viewBox.height > 0
            ? Math.hypot(viewBox.width, viewBox.height) / Math.SQRT2
            : 0
        const vpStyle = getComputedStyle(viewport)
        const cssDiag =
          Math.hypot(Number.parseFloat(vpStyle.width) || 0, Number.parseFloat(vpStyle.height) || 0) / Math.SQRT2
        let diag = cssDiag
        if (style.vectorEffect === 'non-scaling-stroke') diag = Math.max(viewBoxDiag, cssDiag)
        else if (viewBoxDiag > 0) diag = viewBoxDiag
        return diag > 0 ? px + (percent / 100) * diag : Infinity
      }
      // A thick underline can start below the text box. Allow one thickness
      // for the gap and one for the line. Capture double and wavy lines on
      // their own, along with explicit thicknesses unresolved in pixels.
      const decorationExtent = (style: CSSStyleDeclaration): number => {
        if (style.textDecorationLine === 'none') return 0
        const { textDecorationStyle: kind, textDecorationThickness: thickness } = style
        if (kind === 'double' || kind === 'wavy') return Infinity
        if (thickness === 'auto') return 0
        return thickness.endsWith('px') ? 2 * Math.ceil(Number.parseFloat(thickness)) : Infinity
      }
      // Checks whether `element`, or an ancestor of it up to `node`, draws a
      // text decoration across an in-flow pseudo-element of `element`.
      const decorates = (node: Element, element: Element): boolean => {
        const crossed = pseudos.some(pseudo => {
          const { content, cssFloat, display, position } = getComputedStyle(element, pseudo)
          return (
            !['""', 'none', 'normal'].includes(content) &&
            !display.startsWith('inline-') &&
            !['absolute', 'fixed'].includes(position) &&
            cssFloat === 'none'
          )
        })
        if (!crossed) return false
        for (let owner: Element | null = element; owner; owner = owner === node ? null : owner.parentElement) {
          if (getComputedStyle(owner).textDecorationLine !== 'none') return true
        }
        return false
      }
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
            style.outlineStyle === 'none' ? '' : `${style.outlineWidth} ${style.outlineOffset}`
          ]
          const past = extent(drawn.join(' ')) + decorationExtent(style)
          let strokeBy = 0
          if (element instanceof SVGElement) {
            const stroke = strokeWidth(element, style)
            if (stroke > 0) {
              // A non-scaling stroke stays unscaled by its SVG CTM.
              const strokeStretch =
                style.vectorEffect === 'non-scaling-stroke' ? Math.max(1, outerStretch(element)) : stretchOf(element)
              strokeBy = stroke * strokeStretch
            }
          }
          const by = (past === 0 ? 0 : past * stretchOf(element)) + strokeBy
          if (!Number.isFinite(by)) {
            bounded = false
            continue
          }
          for (const box of [element.getBoundingClientRect(), ...textRects(element, style)]) {
            bottom = Math.max(bottom, box.bottom + by)
            left = Math.min(left, box.left - by)
            right = Math.max(right, box.right + by)
            top = Math.min(top, box.top - by)
          }
          if (decorates(node, element)) bounded = false
        }
        return { bounded, box: { height: bottom - top, width: right - left, x: left, y: top } }
      }
      const fixesContaining = (style: CSSStyleDeclaration): boolean =>
        style.transform !== 'none' ||
        style.rotate !== 'none' ||
        style.scale !== 'none' ||
        style.translate !== 'none' ||
        style.filter !== 'none' ||
        style.perspective !== 'none' ||
        style.backdropFilter !== 'none'
      const intersect = (box: PixelBox, clip: PixelBox): PixelBox => ({
        bottom: Math.min(box.bottom, clip.bottom),
        left: Math.max(box.left, clip.left),
        right: Math.min(box.right, clip.right),
        top: Math.max(box.top, clip.top)
      })
      const scrolls = (overflow: string): boolean => overflow === 'auto' || overflow === 'scroll'
      const sx = window.scrollX
      const sy = window.scrollY
      const scrolled = sx !== 0 || sy !== 0
      const { scrollHeight, scrollWidth } = document.documentElement
      const doc = { fullPage: true, height: scrollHeight, width: scrollWidth }
      const view = { fullPage: false, height: window.innerHeight, width: window.innerWidth }
      const items: GroundProbe[] = []
      for (let at = firstIndex; at < firstIndex + total; at++) {
        const node = document.querySelector(`[${marker}="${at}"]`)
        if (!node) throw new Error(`Missing contrast target ${at}`)
        const style = getComputedStyle(node)
        const first = [...node.childNodes].find(child => child.nodeType === Node.TEXT_NODE && child.textContent?.trim())
        measure.font = style.font
        const { fontBoundingBoxAscent: ascent, fontBoundingBoxDescent: descent } = measure.measureText(
          first?.textContent ?? ''
        )
        const fontHeight = ascent + descent
        const above = fontHeight > 0 ? ascent / fontHeight : 1
        const matrix = linearMatrix(node)
        const rects = textRects(node, style, matrix)
          .map(rect => toLineBox(rect, above, fontHeight, matrix))
          .filter(({ height, width }) => width > 0 && height > 0)
        let banded = rects.length > 0
        let alpha = 1
        let pinned = false
        let shifted = false
        let blockMode: 'absolute' | 'fixed' | 'normal' = 'normal'
        const clips: { ancestor: Element; depth: number; style: CSSStyleDeclaration }[] = []
        let depth = 0
        for (let ancestor: Element | null = node; ancestor; ancestor = ancestor.parentElement) {
          const ancestorStyle = getComputedStyle(ancestor)
          alpha *= Number(ancestorStyle.opacity)
          if (ancestorStyle.position === 'fixed' || (scrolled && ancestorStyle.position === 'sticky')) pinned = true
          if (ancestor === document.documentElement || ancestor === document.body) continue
          if (ancestor.scrollTop !== 0 || ancestor.scrollLeft !== 0) shifted = true
          if (
            blockMode !== 'normal' &&
            (fixesContaining(ancestorStyle) || (blockMode === 'absolute' && ancestorStyle.position !== 'static'))
          ) {
            blockMode = 'normal'
          }
          if (
            blockMode === 'normal' &&
            (ancestorStyle.overflowX !== 'visible' || ancestorStyle.overflowY !== 'visible')
          ) {
            clips.push({ ancestor, depth, style: ancestorStyle })
          }
          if (ancestorStyle.position === 'fixed') blockMode = 'fixed'
          else if (ancestorStyle.position === 'absolute') blockMode = 'absolute'
          depth++
        }
        const frame = pinned || shifted ? view : doc
        const ports: Scrollport[] = []
        let visible = { bottom: frame.height, left: 0, right: frame.width, top: 0 }
        let scrollable = visible
        if (!pinned) {
          const left = frame.fullPage ? sx : 0
          const top = frame.fullPage ? sy : 0
          const box = { bottom: top + view.height, left, right: left + view.width, top }
          ports.push({ box, depth: -1, scaleX: 1, scaleY: 1 })
          if (!frame.fullPage) {
            scrollable = { bottom: doc.height - sy, left: -sx, right: doc.width - sx, top: -sy }
          }
        }
        // Each outer scrollport limits the part of the next one a reader can
        // reach. Expand only the scrollable bounds by the remaining travel,
        // leaving the visible bounds at the current scroll offsets.
        for (const clip of clips.toReversed()) {
          const { ancestor } = clip
          const { direction, overflowX, overflowY } = clip.style
          const rect = ancestor.getBoundingClientRect()
          const transform = linearMatrix(ancestor)
          const aligned =
            ancestor instanceof HTMLElement && transform && Math.abs(transform.b) < 1e-6 && Math.abs(transform.c) < 1e-6
          if (!aligned) banded = false
          const scaleX = aligned ? transform.a : 1
          const scaleY = aligned ? transform.d : 1
          const x = (frame.fullPage ? sx : 0) + (scaleX < 0 ? rect.right : rect.left)
          const y = (frame.fullPage ? sy : 0) + (scaleY < 0 ? rect.bottom : rect.top)
          const startX = aligned ? x + ancestor.clientLeft * scaleX : x
          const startY = aligned ? y + ancestor.clientTop * scaleY : y
          const endX = aligned ? startX + ancestor.clientWidth * scaleX : x + rect.width
          const endY = aligned ? startY + ancestor.clientHeight * scaleY : y + rect.height
          const bounds = {
            bottom: overflowY === 'visible' ? Infinity : Math.max(startY, endY),
            left: overflowX === 'visible' ? -Infinity : Math.min(startX, endX),
            right: overflowX === 'visible' ? Infinity : Math.max(startX, endX),
            top: overflowY === 'visible' ? -Infinity : Math.min(startY, endY)
          }
          visible = intersect(visible, bounds)
          scrollable = intersect(scrollable, bounds)
          if (scrollable.left >= scrollable.right || scrollable.top >= scrollable.bottom) break
          const across = scrolls(overflowX) ? ancestor.scrollWidth - ancestor.clientWidth : 0
          const down = scrolls(overflowY) ? ancestor.scrollHeight - ancestor.clientHeight : 0
          if (!across && !down) continue
          ports.push({ box: scrollable, depth: clip.depth, scaleX: across ? scaleX : 0, scaleY: down ? scaleY : 0 })
          const dx = across ? -ancestor.scrollLeft * scaleX : 0
          const dy = down ? -ancestor.scrollTop * scaleY : 0
          const width = across * scaleX * (direction === 'rtl' ? -1 : 1)
          const height = down * scaleY
          scrollable = {
            bottom: scrollable.bottom + dy + Math.max(0, height),
            left: scrollable.left + dx + Math.min(0, width),
            right: scrollable.right + dx + Math.max(0, width),
            top: scrollable.top + dy + Math.min(0, height)
          }
        }
        const place = (box: LineBox): LineBox =>
          !frame.fullPage
            ? box
            : {
                ...box,
                ...(box.quad ? { quad: { ...box.quad, ox: box.quad.ox + sx, oy: box.quad.oy + sy } } : {}),
                x: box.x + sx,
                y: box.y + sy
              }
        const lines = rects.map(place)
        banded &&=
          alpha === 1 &&
          (pinned || !shifted) &&
          lines.every(
            box =>
              box.x >= visible.left &&
              box.y >= visible.top &&
              box.x + box.width <= visible.right &&
              box.y + box.height <= visible.bottom
          )
        const reach = reachOf(node)
        items.push({
          at,
          banded,
          bounded: reach.bounded,
          frame,
          ink: node instanceof SVGElement ? style.fill : style.webkitTextFillColor,
          lines,
          opacity: alpha,
          ports: ports.toReversed(),
          reach: place(reach.box),
          scrollable,
          visible
        })
      }
      return { doc, items, view }
    },
    { firstIndex: offset, marker: GROUND, pseudos: PSEUDOS, read: READ, total: count, transformable: TRANSFORMABLE }
  )
}

// Splits `items` into bands no taller than `MAX_BAND_HEIGHT`, short of a band
// holding one text taller than that alone.
function bandsOf(items: GroundProbe[]): GroundProbe[][] {
  const top = ({ lines }: GroundProbe): number => Math.min(...lines.map(box => box.y))
  const bands: GroundProbe[][] = []
  let start = -Infinity
  for (const item of items.toSorted((one, other) => top(one) - top(other))) {
    const bottom = Math.max(...item.lines.map(box => box.y + box.height))
    if (bottom - start > MAX_BAND_HEIGHT) {
      start = top(item)
      bands.push([])
    }
    bands.at(-1)!.push(item)
  }
  return bands
}

// Checks whether an ancestor of the text `probe` names scrolls it.
function contained(probe: GroundProbe): boolean {
  return probe.ports.some(port => port.depth >= 0)
}

// Checks whether a line box of `text` shares a pixel with the reach of `other`,
// where the paint hiding `other` drops may lie under the ink of `text`.
function crosses(text: GroundProbe, other: GroundProbe): boolean {
  const reach = pixelBox(other.reach)
  return text.lines
    .map(pixelBox)
    .some(
      line =>
        Math.max(line.left, reach.left) < Math.min(line.right, reach.right) &&
        Math.max(line.top, reach.top) < Math.min(line.bottom, reach.bottom)
    )
}

function pixelBox({ height, width, x, y }: LineBox): PixelBox {
  return { bottom: Math.ceil(y + height), left: Math.floor(x), right: Math.ceil(x + width), top: Math.floor(y) }
}

function shiftLine(box: LineBox, dx: number, dy: number): LineBox {
  return {
    ...box,
    ...(box.quad ? { quad: { ...box.quad, ox: box.quad.ox + dx, oy: box.quad.oy + dy } } : {}),
    x: box.x + dx,
    y: box.y + dy
  }
}

// Splits `items` into parts each hidden by one capture, placing a text in the
// first part where neither it nor any text already there crosses the other,
// and an unbounded text in a part of its own.
function partsOf(items: GroundProbe[]): GroundProbe[][] {
  const parts: GroundProbe[][] = []
  for (const item of items) {
    const part = parts.find(held =>
      held.every(other => item.bounded && other.bounded && !crosses(item, other) && !crosses(other, item))
    )
    if (part) part.push(item)
    else parts.push([item])
  }
  return parts
}

// Drops the paint of each `[data-ground]` element `list` numbers where `hide`
// holds, keeping its own text drawn in `fill` where that names one of
// `REDRAWN`, or draws them again where `hide` does not hold.
function setBare(page: Page, hide: boolean, list: number[], fill = ''): Promise<void> {
  const paint = Object.keys(HIDDEN_PAINT)
  return page.evaluate(toggleBare, {
    bare: BARE,
    fill,
    ground: GROUND,
    hide,
    kept: KEPT,
    list,
    paint,
    pseudos: PSEUDOS,
    read: READ
  })
}

// Marks each element `[ground]` numbers in `list` bare where `hide` holds, the
// mark holding `fill`, first pinning the `paint` computed while drawn on every
// other `[read]` element inside one of them and on each of the `pseudos` of an
// element it hides, both of which would otherwise inherit the dropped paint.
// Where `hide` does not hold, lifts the marks and the pins.
function toggleBare({
  bare,
  fill,
  ground,
  hide,
  kept,
  list,
  paint,
  pseudos,
  read
}: {
  bare: string
  fill: string
  ground: string
  hide: boolean
  kept: string
  list: number[]
  paint: string[]
  pseudos: string[]
  read: string
}): void {
  const held = list.map(at => document.querySelector(`[${ground}="${at}"]`)).filter(node => node !== null)
  if (!hide) {
    for (const node of held) node.removeAttribute(bare)
    for (const node of document.querySelectorAll(`[${kept}]`)) node.removeAttribute(kept)
    document.querySelector(`style#${kept}`)?.remove()
    return
  }
  const bared = new Set(held)
  const within = [...new Set(held.flatMap(node => [node, ...node.querySelectorAll('*')]))]
  const hidden = within.filter(node => bared.has(node.closest(`[${read}]`)!))
  const pinned = [
    ...within.filter(node => node.hasAttribute(read) && !bared.has(node)).map(node => ({ node, pseudo: '' })),
    ...hidden
      .flatMap(node => pseudos.map(pseudo => ({ node, pseudo })))
      .filter(({ node, pseudo }) => !['none', 'normal'].includes(getComputedStyle(node, pseudo).content))
  ]
  const rules = pinned.map(({ node, pseudo }, at) => {
    const style = getComputedStyle(node, pseudo)
    const values = paint.map(name => `${name}: ${style.getPropertyValue(name)} !important;`)
    if (!node.hasAttribute(kept)) node.setAttribute(kept, String(at))
    return `[${kept}="${node.getAttribute(kept)}"]${pseudo} { ${values.join(' ')} }`
  })
  const pins = document.createElement('style')
  pins.id = kept
  pins.textContent = rules.join('\n')
  document.head.append(pins)
  for (const node of held) node.setAttribute(bare, fill)
}

// Captures the `clip` of the page in CSS pixels with animations stopped,
// returning the PNG in base64.
async function capture(page: Page, clip: Clip, fullPage: boolean): Promise<string> {
  const shot = await page.screenshot({ animations: 'disabled', clip, fullPage, scale: 'css' })
  return shot.toString('base64')
}

// Bounds `boxes` in whole pixels inside `frame`, returning nothing where the
// bound holds no pixel.
function clipOf(boxes: LineBox[], { height, width }: Frame): Clip | undefined {
  const minX = Math.max(0, Math.floor(Math.min(...boxes.map(box => box.x))))
  const minY = Math.max(0, Math.floor(Math.min(...boxes.map(box => box.y))))
  const maxX = Math.min(width, Math.ceil(Math.max(...boxes.map(box => box.x + box.width))))
  const maxY = Math.min(height, Math.ceil(Math.max(...boxes.map(box => box.y + box.height))))
  return maxX > minX && maxY > minY ? { height: maxY - minY, width: maxX - minX, x: minX, y: minY } : undefined
}

// Captures one tight clipped band of the frame once as drawn and once for each
// of `parts` with the text of every element in the part transparent, returning
// the `Ground` of each item, read over its whole line boxes, past its element's
// border included. An item with a blank line holds no pair.
async function captureBand(page: Page, parts: GroundProbe[][], frame: Frame): Promise<Map<number, Ground>> {
  const batch = parts.flat()
  const clip = clipOf(
    batch.flatMap(item => item.lines).filter(box => box.width > 0 && box.height > 0),
    frame
  )
  if (!clip) return new Map(batch.map(({ at, ink, opacity }) => [at, { ink, opacity, pixels: [] }]))
  const captured = (): Promise<string> => capture(page, clip, frame.fullPage)
  const transparent = async (held: GroundProbe[]): Promise<string> => {
    const list = held.map(item => item.at)
    await setBare(page, true, list)
    try {
      return await captured()
    } finally {
      await setBare(page, false, list)
    }
  }
  const shown = await captured()
  const bare = await Array.fromAsync(parts, transparent)
  const shift = (box: LineBox): LineBox => shiftLine(box, -clip.x, -clip.y)
  const groups = parts.flatMap((part, hidden) =>
    part.map(item => ({
      hidden,
      lines: item.lines.filter(box => box.width > 0 && box.height > 0).map(shift)
    }))
  )
  const read = await page.evaluate(underInk, { bare, groups, shown })
  const pixels = ({ blank, pairs }: (typeof read)[number]): [string, string][] => (blank.length > 0 ? [] : pairs)
  return new Map(batch.map(({ at, ink, opacity }, index) => [at, { ink, opacity, pixels: pixels(read[index]!) }]))
}

// Reads the `Ground` of the text `probe` names again once it sits at the center
// of each scroll container holding it, clear of a strip a container draws at
// its edge, and restores each container's scroll offset afterward. The reading
// adds the pairs `seen` to its own, and holds none where a line of the text is
// covered at the center too.
async function centered(page: Page, probe: GroundProbe, seen: [string, string][]): Promise<Ground> {
  const element = page.locator(`[${GROUND}="${probe.at}"]`)
  const views = probe.ports.filter(port => port.depth >= 0)
  const saved = await element.evaluate((node, ports) => {
    const ancestors: Element[] = []
    for (let ancestor: Element | null = node; ancestor; ancestor = ancestor.parentElement) ancestors.push(ancestor)
    // Measures the travel in the container's own pixels, `scale` to a viewport
    // pixel, from the middle of its client area to the middle of the text, zero
    // along an axis the container does not scroll.
    const travel = (text: number, middle: number, scale: number): number => (scale ? (text - middle) / scale : 0)
    return ports.map(({ depth, scaleX, scaleY }) => {
      const container = ancestors[depth]!
      const { clientHeight, clientLeft, clientTop, clientWidth, scrollLeft, scrollTop } = container
      const box = container.getBoundingClientRect()
      const rect = node.getBoundingClientRect()
      const middleX = (scaleX < 0 ? box.right : box.left) + (clientLeft + clientWidth / 2) * scaleX
      const middleY = (scaleY < 0 ? box.bottom : box.top) + (clientTop + clientHeight / 2) * scaleY
      container.scrollBy({
        behavior: 'instant',
        left: travel(rect.x + rect.width / 2, middleX, scaleX),
        top: travel(rect.y + rect.height / 2, middleY, scaleY)
      })
      return { depth, left: scrollLeft, top: scrollTop }
    })
  }, views)
  try {
    const ground = await groundOf(page, (await probeGrounds(page, 1, probe.at)).items[0]!)
    const blank = ground.covered || ground.pixels.length === 0
    return { ...ground, pixels: blank ? [] : [...seen, ...ground.pixels] }
  } finally {
    await element.evaluate((node, offsets) => {
      const ancestors: Element[] = []
      for (let ancestor: Element | null = node; ancestor; ancestor = ancestor.parentElement) ancestors.push(ancestor)
      for (const { depth, left, top } of offsets) ancestors[depth]!.scrollTo({ behavior: 'instant', left, top })
    }, saved)
  }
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
    if (grounds.length > 0) {
      for (const node of [run.incomplete, run.passes, run.violations].flatMap(contrast)) {
        node.element?.setAttribute(settings.read, '')
      }
      grounds.forEach((node, at) => {
        node.element?.setAttribute(settings.marker, String(at))
      })
    }
    return {
      findings: run.violations.map(result => ({ id: result.id, targets: targets(result.nodes) })),
      unresolved: targets(grounds)
    }
  }, options)
  if (unresolved.length === 0) return findings
  const style = await page.addStyleTag({ content: captureStyles })
  try {
    const failed = await contrastFailures(page, unresolved)
    return failed.length > 0 ? [...findings, { id: 'color-contrast', targets: failed }] : findings
  } finally {
    await style.evaluate(
      (sheet, markers) => {
        if (sheet instanceof HTMLStyleElement) sheet.remove()
        for (const marker of markers) {
          for (const node of document.querySelectorAll(`[${marker}]`)) node.removeAttribute(marker)
        }
      },
      [GROUND, READ]
    )
  }
}

// Names each unresolved text whose lowest ratio falls under the text floor. A
// text in a scroll container that changed no pixel of its band is read again
// alone, which redraws it. Where that reading is `matched`, the text shows in
// the color of its ground and fails. Where it is not, something covers a line
// of the text, and it is read once more at the center of its containers,
// beside the pairs its other lines held where it was first read.
async function contrastFailures(page: Page, unresolved: string[]): Promise<string[]> {
  const { doc, items, view } = await probeGrounds(page, unresolved.length)
  const grounds = new Map<number, Ground>()
  const banded = items.filter(item => item.banded)
  const frames = [
    { frame: view, held: banded.filter(item => !item.frame.fullPage) },
    { frame: doc, held: banded.filter(item => item.frame.fullPage) }
  ]
  for (const { frame, held } of frames) {
    for (const band of bandsOf(held)) {
      for (const [at, ground] of await captureBand(page, partsOf(band), frame)) grounds.set(at, ground)
    }
  }
  const failed: string[] = []
  for (const [at, target] of unresolved.entries()) {
    const item = items[at]!
    const first = grounds.get(at)
    const blank = (reading: Ground): boolean => contained(item) && reading.pixels.length === 0
    const read = first && !blank(first) ? first : await groundOf(page, item)
    const hidden = read.covered || (blank(read) && !read.matched)
    const ground = hidden ? await centered(page, item, read.pixels) : read
    const ratio = lowestContrast(ground)
    if (ratio < textFloor) failed.push(`${target} at ${ratio.toFixed(2)}:1`)
  }
  return failed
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

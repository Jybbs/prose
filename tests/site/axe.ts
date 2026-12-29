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
// baseline, where a descender crossing an underline cannot reach. The capture
// clips the page to the element's visible text line boxes so visible overflow
// past the element's box stays included, stepping through scrollable containers
// so every scrollable line is read, captured once as drawn, once with its text
// transparent, and once more with every faded element from it up drawn opaque.
async function groundOf(page: Page, at: number): Promise<Ground> {
  const element = page.locator(`[${GROUND}="${at}"]`)
  const scrollState = await element.evaluate(node => {
    const ancestors: { left: number; top: number }[] = []
    for (let ancestor: Element | null = node; ancestor; ancestor = ancestor.parentElement) {
      if (ancestor === document.documentElement || ancestor === document.body) continue
      ancestors.push({ left: ancestor.scrollLeft, top: ancestor.scrollTop })
    }
    return { ancestors, windowX: window.scrollX, windowY: window.scrollY }
  })
  const measure = () =>
    element.evaluate(
      (node, { marker, transformable }) => {
        const style = getComputedStyle(node)
        const range = document.createRange()
        const measureContext = new OffscreenCanvas(1, 1).getContext('2d')!
        const nonBreakingSpace = /[\u00A0\u1680\u2000-\u200A\u202F\u205F\u3000]/
        const pushRange = (text: ChildNode, start: number, end: number, into: DOMRect[]): void => {
          range.setStart(text, start)
          range.setEnd(text, end)
          for (const rect of range.getClientRects()) {
            if (rect.width > 0 && rect.height > 0) into.push(rect)
          }
        }
        const axes: Record<string, string> = { '': '0, 0, 1', x: '1, 0, 0', y: '0, 1, 0', z: '0, 0, 1' }
        const ratio = (value: string): number => Number.parseFloat(value) / (value.endsWith('%') ? 100 : 1)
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
        const ownMatrix = (targetStyle: CSSStyleDeclaration): DOMMatrixReadOnly => {
          const { display, rotate, scale, transform, zoom } = targetStyle
          let matrix = new DOMMatrixReadOnly()
          const factor = ratio(zoom)
          if (factor !== 1) matrix = matrix.scale(factor, factor)
          if (transformable.includes(display)) {
            const turn = rotate.split(' ')
            const angle = turn.pop()
            const [x = '1', y = x, z = '1'] = scale.split(' ')
            const composed = [
              rotate === 'none' ? '' : `rotate3d(${axes[turn.join()] ?? turn.join(', ')}, ${angle})`,
              scale === 'none' ? '' : `scale3d(${[x, y, z].map(ratio).join(', ')})`,
              transform === 'none' ? '' : transform
            ].filter(part => part !== '')
            if (composed.length > 0) matrix = matrix.multiply(new DOMMatrixReadOnly(composed.join(' ')))
          }
          return matrix
        }
        const linearMatrix = (target: Element): DOMMatrixReadOnly | null => {
          if (target instanceof SVGGraphicsElement) {
            const ctm = target.getScreenCTM()
            return ctm ? DOMMatrixReadOnly.fromMatrix(ctm) : null
          }
          let matrix = new DOMMatrixReadOnly()
          for (let ancestor: Element | null = target; ancestor; ancestor = ancestor.parentElement) {
            const ancestorStyle = getComputedStyle(ancestor)
            if (ancestor !== target) {
              if (ancestorStyle.perspective !== 'none') {
                const depth = Number.parseFloat(ancestorStyle.perspective)
                if (Number.isFinite(depth) && depth > 0) {
                  matrix = new DOMMatrixReadOnly(`perspective(${depth}px)`).multiply(matrix)
                } else if (Math.abs(matrix.m13) > 1e-6 || Math.abs(matrix.m23) > 1e-6 || Math.abs(matrix.m43) > 1e-6) {
                  return null
                }
              }
              if (!isPlanar(matrix)) return null
              if (ancestorStyle.transformStyle !== 'preserve-3d') matrix = flatten(matrix)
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
        const texts = [...node.childNodes].filter(
          child => child.nodeType === Node.TEXT_NODE && child.textContent?.trim()
        )
        measureContext.font = style.font
        const { fontBoundingBoxAscent: ascent, fontBoundingBoxDescent: descent } = measureContext.measureText(
          texts[0]?.textContent ?? ''
        )
        const fontHeight = ascent + descent
        const above = fontHeight > 0 ? ascent / fontHeight : 1
        const matrix = linearMatrix(node)
        const splitWords = style.whiteSpace === 'break-spaces'
        const rawLines: LineBox[] = texts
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
                  pushRange(text, lineIndex + wordIndex, lineIndex + wordIndex + word[0].length, rects)
                }
                continue
              }
              pushRange(text, lineIndex + lead, lineIndex + segment.replace(/\s+$/, '').length, rects)
            }
            return rects
          })
          .map(rect => toLineBox(rect, above, fontHeight, matrix))
          .filter(({ height, width }) => width > 0 && height > 0)
        const winScrolled = window.scrollX !== 0 || window.scrollY !== 0
        let alpha = 1
        let hasScrollable = false
        let pinned = false
        let shifted = false
        let blockMode: 'absolute' | 'fixed' | 'normal' = 'normal'
        let tracked = rawLines.map((line, index) => ({ clippedByScroll: false, index, line }))
        const clipBoxOf = (ancestor: Element): PixelBox => {
          const box = ancestor.getBoundingClientRect()
          if (
            ancestor instanceof HTMLElement &&
            Math.abs(box.width - ancestor.offsetWidth) < 1 &&
            Math.abs(box.height - ancestor.offsetHeight) < 1
          ) {
            const left = box.left + ancestor.clientLeft
            const top = box.top + ancestor.clientTop
            return { bottom: top + ancestor.clientHeight, left, right: left + ancestor.clientWidth, top }
          }
          return { bottom: box.bottom, left: box.left, right: box.right, top: box.top }
        }
        const clipTo = (box: PixelBox, clipX: boolean, clipY: boolean, scrollX: boolean, scrollY: boolean): void => {
          tracked = tracked
            .map(entry => {
              const { line } = entry
              const trimmed =
                (scrollX && (line.x < box.left - 1e-3 || line.x + line.width > box.right + 1e-3)) ||
                (scrollY && (line.y < box.top - 1e-3 || line.y + line.height > box.bottom + 1e-3))
              const left = clipX ? Math.max(line.x, box.left) : line.x
              const top = clipY ? Math.max(line.y, box.top) : line.y
              const right = clipX ? Math.min(line.x + line.width, box.right) : line.x + line.width
              const bottom = clipY ? Math.min(line.y + line.height, box.bottom) : line.y + line.height
              return {
                clippedByScroll: entry.clippedByScroll || trimmed,
                index: entry.index,
                line: { ...line, height: bottom - top, width: right - left, x: left, y: top }
              }
            })
            .filter(({ line }) => line.width > 0 && line.height > 0)
        }
        const fixesContaining = (ancestorStyle: CSSStyleDeclaration): boolean =>
          ancestorStyle.transform !== 'none' ||
          ancestorStyle.rotate !== 'none' ||
          ancestorStyle.scale !== 'none' ||
          ancestorStyle.translate !== 'none' ||
          ancestorStyle.filter !== 'none' ||
          ancestorStyle.perspective !== 'none' ||
          ancestorStyle.backdropFilter !== 'none'
        for (let ancestor: Element | null = node; ancestor; ancestor = ancestor.parentElement) {
          const ancestorStyle = getComputedStyle(ancestor)
          const own = Number(ancestorStyle.opacity)
          alpha *= own
          if (own < 1) ancestor.setAttribute(marker, '')
          if (ancestorStyle.position === 'fixed' || (winScrolled && ancestorStyle.position === 'sticky')) {
            pinned = true
          }
          if (ancestor === document.documentElement || ancestor === document.body) continue
          if (ancestor.scrollTop !== 0 || ancestor.scrollLeft !== 0) shifted = true
          if (ancestor !== node) {
            if (blockMode === 'fixed' && fixesContaining(ancestorStyle)) blockMode = 'normal'
            if (blockMode === 'absolute' && (ancestorStyle.position !== 'static' || fixesContaining(ancestorStyle))) {
              blockMode = 'normal'
            }
          }
          if (blockMode === 'normal') {
            const clipX = ancestorStyle.overflowX !== 'visible'
            const clipY = ancestorStyle.overflowY !== 'visible'
            const scrollX =
              (ancestorStyle.overflowX === 'auto' || ancestorStyle.overflowX === 'scroll') &&
              ancestor.scrollWidth > ancestor.clientWidth
            const scrollY =
              (ancestorStyle.overflowY === 'auto' || ancestorStyle.overflowY === 'scroll') &&
              ancestor.scrollHeight > ancestor.clientHeight
            if (scrollX || scrollY) hasScrollable = true
            if (clipX || clipY) clipTo(clipBoxOf(ancestor), clipX, clipY, scrollX, scrollY)
          }
          if (ancestorStyle.position === 'fixed') blockMode = 'fixed'
          else if (ancestorStyle.position === 'absolute') blockMode = 'absolute'
        }
        const useFullPage = !pinned && !shifted
        const { scrollHeight, scrollWidth } = document.documentElement
        const frame: Frame = useFullPage
          ? { fullPage: true, height: scrollHeight, width: scrollWidth }
          : { fullPage: false, height: window.innerHeight, width: window.innerWidth }
        const visible = tracked
          .map(({ clippedByScroll, index, line }) => {
            const placed = useFullPage
              ? {
                  ...line,
                  ...(line.quad
                    ? { quad: { ...line.quad, ox: line.quad.ox + window.scrollX, oy: line.quad.oy + window.scrollY } }
                    : {}),
                  x: line.x + window.scrollX,
                  y: line.y + window.scrollY
                }
              : line
            const outOfViewport =
              !useFullPage &&
              !pinned &&
              (placed.x < -1e-3 ||
                placed.y < -1e-3 ||
                placed.x + placed.width > frame.width + 1e-3 ||
                placed.y + placed.height > frame.height + 1e-3)
            const left = Math.max(placed.x, 0)
            const top = Math.max(placed.y, 0)
            const right = Math.min(placed.x + placed.width, frame.width)
            const bottom = Math.min(placed.y + placed.height, frame.height)
            return {
              clippedByScroll: clippedByScroll || outOfViewport,
              index,
              line: { ...placed, height: bottom - top, width: right - left, x: left, y: top }
            }
          })
          .filter(({ line }) => line.width > 0 && line.height > 0)
        return {
          canScroll: hasScrollable || (!pinned && shifted),
          count: rawLines.length,
          frame,
          ink: node instanceof SVGElement ? style.fill : style.webkitTextFillColor,
          opacity: alpha,
          raw: rawLines.map(({ height, width, x, y }) => ({ height, width, x, y })),
          visible
        }
      },
      { marker: UNDER, transformable: TRANSFORMABLE }
    )
  const scrollLineIntoView = (target: { height: number; width: number; x: number; y: number }): Promise<boolean> =>
    element.evaluate((node, box) => {
      const fixesContaining = (ancestorStyle: CSSStyleDeclaration): boolean =>
        ancestorStyle.transform !== 'none' ||
        ancestorStyle.rotate !== 'none' ||
        ancestorStyle.scale !== 'none' ||
        ancestorStyle.translate !== 'none' ||
        ancestorStyle.filter !== 'none' ||
        ancestorStyle.perspective !== 'none' ||
        ancestorStyle.backdropFilter !== 'none'
      const clipBoxOf = (ancestor: Element): PixelBox => {
        const rect = ancestor.getBoundingClientRect()
        if (
          ancestor instanceof HTMLElement &&
          Math.abs(rect.width - ancestor.offsetWidth) < 1 &&
          Math.abs(rect.height - ancestor.offsetHeight) < 1
        ) {
          const left = rect.left + ancestor.clientLeft
          const top = rect.top + ancestor.clientTop
          return { bottom: top + ancestor.clientHeight, left, right: left + ancestor.clientWidth, top }
        }
        return { bottom: rect.bottom, left: rect.left, right: rect.right, top: rect.top }
      }
      let left = box.x
      let top = box.y
      const { height, width } = box
      const winScrolled = window.scrollX !== 0 || window.scrollY !== 0
      let moved = false
      let pinned = false
      let shifted = false
      let blockMode: 'absolute' | 'fixed' | 'normal' = 'normal'
      const scrollAncestor = (container: Element, containerStyle: CSSStyleDeclaration): void => {
        const scrollX =
          (containerStyle.overflowX === 'auto' || containerStyle.overflowX === 'scroll') &&
          container.scrollWidth > container.clientWidth
        const scrollY =
          (containerStyle.overflowY === 'auto' || containerStyle.overflowY === 'scroll') &&
          container.scrollHeight > container.clientHeight
        if (!scrollX && !scrollY) return
        const view = clipBoxOf(container)
        let nextLeft = container.scrollLeft
        let nextTop = container.scrollTop
        if (scrollX && (left < view.left || left + width > view.right)) nextLeft += left - view.left
        if (scrollY && (top < view.top || top + height > view.bottom)) nextTop += top - view.top
        if (nextLeft === container.scrollLeft && nextTop === container.scrollTop) return
        const prevLeft = container.scrollLeft
        const prevTop = container.scrollTop
        container.scrollTo({ behavior: 'instant', left: nextLeft, top: nextTop })
        const dx = container.scrollLeft - prevLeft
        const dy = container.scrollTop - prevTop
        if (dx === 0 && dy === 0) return
        moved = true
        left -= dx
        top -= dy
      }
      for (let ancestor: Element | null = node; ancestor; ancestor = ancestor.parentElement) {
        const ancestorStyle = getComputedStyle(ancestor)
        if (ancestorStyle.position === 'fixed' || (winScrolled && ancestorStyle.position === 'sticky')) pinned = true
        if (ancestor === document.documentElement || ancestor === document.body) continue
        if (ancestor !== node) {
          if (blockMode === 'fixed' && fixesContaining(ancestorStyle)) blockMode = 'normal'
          if (blockMode === 'absolute' && (ancestorStyle.position !== 'static' || fixesContaining(ancestorStyle))) {
            blockMode = 'normal'
          }
        }
        if (blockMode === 'normal') scrollAncestor(ancestor, ancestorStyle)
        if (ancestor.scrollTop !== 0 || ancestor.scrollLeft !== 0) shifted = true
        if (ancestorStyle.position === 'fixed') blockMode = 'fixed'
        else if (ancestorStyle.position === 'absolute') blockMode = 'absolute'
      }
      if (!pinned && shifted) {
        let nextX = window.scrollX
        let nextY = window.scrollY
        if (left < 0 || left + width > window.innerWidth) nextX += left
        if (top < 0 || top + height > window.innerHeight) nextY += top
        if (nextX !== window.scrollX || nextY !== window.scrollY) {
          const prevX = window.scrollX
          const prevY = window.scrollY
          window.scrollTo({ behavior: 'instant', left: nextX, top: nextY })
          if (window.scrollX !== prevX || window.scrollY !== prevY) moved = true
        }
      }
      return moved
    }, target)
  let bared = false
  let scrolled = false
  const captureLines = async (lines: LineBox[], frame: Frame, opacity: number): Promise<[string, string][]> => {
    const minX = Math.max(0, Math.floor(Math.min(...lines.map(box => box.x))))
    const minY = Math.max(0, Math.floor(Math.min(...lines.map(box => box.y))))
    const maxX = Math.min(frame.width, Math.ceil(Math.max(...lines.map(box => box.x + box.width))))
    const maxY = Math.min(frame.height, Math.ceil(Math.max(...lines.map(box => box.y + box.height))))
    const clip = { height: maxY - minY, width: maxX - minX, x: minX, y: minY }
    if (clip.width <= 0 || clip.height <= 0) return []
    const options = { animations: 'disabled' as const, clip, fullPage: frame.fullPage, scale: 'css' as const }
    const captured = async (): Promise<string> => (await page.screenshot(options)).toString('base64')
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
    const shifted = lines.map(box => shiftLine(box, -minX, -minY))
    return page.evaluate(underInk, { bare, lines: shifted, shown, under })
  }
  try {
    let state = await measure()
    const { ink, opacity } = state
    if (state.count === 0) return { ink, opacity, pixels: [] }
    if (!state.canScroll) {
      if (state.visible.length === 0) return { ink, opacity, pixels: [] }
      const visibleLines = state.visible.map(item => item.line)
      const pixels = await captureLines(visibleLines, state.frame, opacity)
      return { ink, opacity, pixels }
    }
    const covered = new Set<number>()
    const allPixels = new Map<string, [string, string]>()
    let capturedAny = false
    const record = async (lines: LineBox[], frame: Frame): Promise<boolean> => {
      const pixels = await captureLines(lines, frame, opacity)
      if (pixels.length === 0) return false
      for (const pair of pixels) allPixels.set(pair.join(), pair)
      capturedAny = true
      return true
    }
    const initial = state.visible.filter(item => !item.clippedByScroll)
    if (initial.length > 0) {
      for (const item of initial) covered.add(item.index)
      const initialLines = initial.map(item => item.line)
      if (!(await record(initialLines, state.frame))) return { ink, opacity, pixels: [] }
    }
    for (let index = 0; index < state.count; index++) {
      if (covered.has(index)) continue
      const target = state.raw[index]
      if (!target) continue
      const moved = await scrollLineIntoView(target)
      if (moved) {
        scrolled = true
        state = await measure()
      }
      const batch = state.visible.filter(
        item => !covered.has(item.index) && (!item.clippedByScroll || item.index === index)
      )
      covered.add(index)
      if (batch.length === 0) continue
      for (const item of batch) covered.add(item.index)
      const batchLines = batch.map(item => item.line)
      if (!(await record(batchLines, state.frame))) return { ink, opacity, pixels: [] }
    }
    return { ink, opacity, pixels: capturedAny ? [...allPixels.values()] : [] }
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
  const colors = new Map<string, [string, string]>()
  for (const [index, { height, quad, width, x, y }] of lines.entries()) {
    const bottom = Math.min(ground.height, Math.ceil(y + height))
    const right = Math.min(ground.width, Math.ceil(x + width))
    let changed = false
    for (let row = Math.max(0, Math.floor(y)); row < bottom; row++) {
      for (let column = Math.max(0, Math.floor(x)); column < right; column++) {
        if (quad && !inQuad(quad, column + 0.5, row + 0.5, true)) continue
        const at = (row * ground.width + column) * 4
        const inked = ground.data.subarray(at, at + 3).some((channel, part) => channel !== drawn.data[at + part])
        if (!inked) continue
        const pair: [string, string] = [color(ground, at), color(beneath, at)]
        colors.set(pair.join(), pair)
        if (
          !changed &&
          !lines.some((other, otherIndex) => otherIndex !== index && inLine(other, column + 0.5, row + 0.5))
        ) {
          changed = true
        }
      }
    }
    if (!changed) return []
  }
  return [...colors.values()]
}

// Decodes the captures in the page and returns, for each batched item, the
// distinct colors the bare capture `hidden` names holds at the pixels the drawn
// capture differs on inside the item's text line boxes.
async function underInkBatch({
  bare,
  groups,
  shown
}: {
  bare: string[]
  groups: { hidden: number; lines: LineBox[] }[]
  shown: string
}): Promise<[string, string][][]> {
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
  return groups.map(({ hidden, lines }) => {
    const ground = grounds[hidden]!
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
          const shade = color(ground, pixel)
          colors.set(shade, [shade, shade])
          if (
            !changed &&
            !lines.some((other, otherIndex) => otherIndex !== index && inLine(other, column + 0.5, row + 0.5))
          ) {
            changed = true
          }
        }
      }
      if (!changed) return []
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
// outline, stroke, underline offset, and text decoration thickness drawn around
// it, stretched by every `transform`, `rotate`, `scale`, and `zoom` from the
// element up to the root.
// A `::before` or `::after` stays drawn while its element is hidden, so it adds
// no reach. An element is unbounded where it or a descendant sharing its paint
// draws a decoration of uncertain extent or across an in-flow `::before` or
// `::after`, or draws past its box under a perspective or a preserved 3D space.
function probeGrounds(page: Page, count: number): Promise<{ doc: Frame; items: GroundProbe[]; view: Frame }> {
  return page.evaluate(
    ({ marker, pseudos, read, total, transformable }) => {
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
      const pushRange = (text: ChildNode, start: number, end: number, into: DOMRect[]): void => {
        range.setStart(text, start)
        range.setEnd(text, end)
        for (const rect of range.getClientRects()) {
          if (rect.width > 0 && rect.height > 0) into.push(rect)
        }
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
        const { display, rotate, scale, transform, zoom } = elementStyle
        let matrix = new DOMMatrixReadOnly()
        const factor = ratio(zoom)
        if (factor !== 1) matrix = matrix.scale(factor, factor)
        if (transformable.includes(display)) {
          const turn = rotate.split(' ')
          const angle = turn.pop()
          const [x = '1', y = x, z = '1'] = scale.split(' ')
          const composed = [
            rotate === 'none' ? '' : `rotate3d(${axes[turn.join()] ?? turn.join(', ')}, ${angle})`,
            scale === 'none' ? '' : `scale3d(${[x, y, z].map(ratio).join(', ')})`,
            transform === 'none' ? '' : transform
          ].filter(part => part !== '')
          if (composed.length > 0) matrix = matrix.multiply(new DOMMatrixReadOnly(composed.join(' ')))
        }
        return matrix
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
            if (ancestorStyle.transformStyle !== 'preserve-3d') matrix = flatten(matrix)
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
      const textRects = (element: Element, style: CSSStyleDeclaration): DOMRect[] => {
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
                  pushRange(text, lineIndex + wordIndex, lineIndex + wordIndex + word[0].length, rects)
                }
                continue
              }
              pushRange(text, lineIndex + lead, lineIndex + segment.replace(/\s+$/, '').length, rects)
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
        const fontHeight = ascent + descent
        const above = fontHeight > 0 ? ascent / fontHeight : 1
        const matrix = linearMatrix(node)
        const rects = textRects(node, style)
          .map(rect => toLineBox(rect, above, fontHeight, matrix))
          .filter(({ height, width }) => width > 0 && height > 0)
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
        const place = (box: LineBox): LineBox =>
          pinned
            ? box
            : {
                ...box,
                ...(box.quad ? { quad: { ...box.quad, ox: box.quad.ox + sx, oy: box.quad.oy + sy } } : {}),
                x: box.x + sx,
                y: box.y + sy
              }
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
    { marker: GROUND, pseudos: PSEUDOS, read: READ, total: count, transformable: TRANSFORMABLE }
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
// holds, or draws them again where it does not.
function setBare(page: Page, hide: boolean, list: number[]): Promise<void> {
  const paint = Object.keys(HIDDEN_PAINT)
  return page.evaluate(toggleBare, {
    bare: BARE,
    ground: GROUND,
    hide,
    kept: KEPT,
    list,
    paint,
    pseudos: PSEUDOS,
    read: READ
  })
}

// Marks each element `[ground]` numbers in `list` bare where `hide` holds, first
// pinning the `paint` computed while drawn on every other `[read]` element
// inside one of them and on each of the `pseudos` of an element it hides, both
// of which would otherwise inherit the dropped paint. Where `hide` does not
// hold, lifts the marks and the pins.
function toggleBare({
  bare,
  ground,
  hide,
  kept,
  list,
  paint,
  pseudos,
  read
}: {
  bare: string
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
  for (const node of held) node.setAttribute(bare, '')
}

// Captures one tight clipped band of the frame once as drawn and once for each
// of `parts` with the text of every element in the part transparent, returning
// the `Ground` of each item, read over its whole line boxes, past its element's
// border included.
async function captureBand(
  page: Page,
  parts: GroundProbe[][],
  { fullPage, height, width }: Frame
): Promise<Map<number, Ground>> {
  const batch = parts.flat()
  const allBoxes = batch.flatMap(item => item.lines).filter(box => box.width > 0 && box.height > 0)
  if (allBoxes.length === 0) {
    return new Map(batch.map(({ at, ink, opacity }) => [at, { ink, opacity, pixels: [] }]))
  }
  const minX = Math.max(0, Math.floor(Math.min(...allBoxes.map(box => box.x))))
  const minY = Math.max(0, Math.floor(Math.min(...allBoxes.map(box => box.y))))
  const maxX = Math.min(width, Math.ceil(Math.max(...allBoxes.map(box => box.x + box.width))))
  const maxY = Math.min(height, Math.ceil(Math.max(...allBoxes.map(box => box.y + box.height))))
  const clip = { height: maxY - minY, width: maxX - minX, x: minX, y: minY }
  if (clip.width <= 0 || clip.height <= 0) {
    return new Map(batch.map(({ at, ink, opacity }) => [at, { ink, opacity, pixels: [] }]))
  }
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
  const shift = (box: LineBox): LineBox => shiftLine(box, -minX, -minY)
  const groups = parts.flatMap((part, hidden) =>
    part.map(item => ({
      hidden,
      lines: item.lines.filter(box => box.width > 0 && box.height > 0).map(shift)
    }))
  )
  const pixels = await page.evaluate(underInkBatch, { bare, groups, shown })
  return new Map(batch.map(({ at, ink, opacity }, index) => [at, { ink, opacity, pixels: pixels[index]! }]))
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
  const frames = [
    { frame: view, held: banded.filter(item => item.pinned) },
    { frame: doc, held: banded.filter(item => !item.pinned) }
  ]
  for (const { frame, held } of frames) {
    for (const band of bandsOf(held)) {
      for (const [at, ground] of await captureBand(page, partsOf(band), frame)) grounds.set(at, ground)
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

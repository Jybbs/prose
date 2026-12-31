import type { Browser, BrowserContext, Page } from 'playwright'
import { inject } from 'vitest'

import { audit, prepareAxe } from '../axe'
import type { Finding } from '../axe'

import { connect } from '../browser'
import { bundleContext, open, PAGES, WIDE } from './bundle'

// The one color scheme the Vitest project running this file audits.
const SCHEME = inject('scheme')

// Sets `style` on a paragraph holding `content` over a gradient, a ground
// `axe-core` leaves unresolved.
const onGradient = (style: string, content = 'Text'): string =>
  `<p style="background: linear-gradient(#fff, #fefefe); ${style}">${content}</p>`

const FADED = `<div style="opacity: .25">${onGradient('color: #000')}</div>`
// Texts the pixel fallback reads, each on a ground `axe-core` leaves unresolved,
// the two grays holding 4.44:1 and 4.50:1 on the #fefefe end of the gradient.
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
  },
  {
    fails: false,
    html:
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; font-size: 16px; line-height: 20px; ' +
      'margin: 0; transform: skewY(45deg); transform-origin: 0 0; width: min-content">LongerFirstWord Short</p>',
    text: 'skewed wrapped text whose second line AABB falls inside the first'
  },
  {
    fails: false,
    html: onGradient('color: #000; white-space: pre', 'First\n   \nSecond'),
    text: 'preformatted text with a whitespace-only interior line'
  },
  {
    fails: false,
    html: `<div style="opacity: .9">${onGradient('color: #000; white-space: pre', 'First\n   \nSecond')}</div>`,
    text: 'faded preformatted text with a whitespace-only interior line'
  },
  {
    fails: false,
    html:
      '<div style="height: 40px; overflow: auto"><div style="height: 80px"></div>' +
      `<div style="opacity: .9">${onGradient('color: #000')}</div></div>`,
    text: 'faded text below the fold of an unscrolled scroll container'
  },
  {
    fails: false,
    html:
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; font-size: 16px; left: 0; ' +
      'line-height: 20px; margin: 0; position: fixed; top: -20px; width: min-content">First Second</p>',
    text: 'fixed two-line text whose first line sits above the viewport'
  },
  {
    fails: false,
    html:
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; font: 16px/40px monospace; left: -50px; ' +
      'margin: 0; position: fixed; top: 12px; transform: skewY(-45deg); transform-origin: 0 0; white-space: pre">' +
      'Above the corner\nAcross the corner</p>',
    text: 'skewed fixed text whose first line misses the viewport despite its bounding box'
  },
  // The two rotations cancel the shear only while the child retains its depth.
  // Once flattened, the shorter second line lies inside the first line's bounds.
  ...['overflow: hidden', 'opacity: .9'].map(group => ({
    fails: false,
    html:
      `<div style="${group}; height: 280px; transform: rotateX(-60deg); transform-origin: 0 0; ` +
      'transform-style: preserve-3d; width: 240px">' +
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; font: 16px/20px monospace; margin: 0; ' +
      'transform: rotateY(60deg) matrix(1, 1.5, 0, 1, 0, 0); transform-origin: 0 0; width: min-content">' +
      'LongerFirstWord Short</p></div>',
    text: `wrapped text flattened by ${group} under preserve-3d`
  })),
  {
    fails: false,
    html:
      '<div style="perspective: 500px">' +
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; font-size: 16px; line-height: 20px; ' +
      'margin: 0; transform: skewY(45deg); transform-origin: 0 0; width: min-content">LongerFirstWord Short</p>' +
      '</div>',
    text: 'skewed wrapped text under a perspective ancestor'
  },
  {
    fails: false,
    html:
      '<div style="opacity: .9; perspective: 500px">' +
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; font-size: 16px; line-height: 20px; ' +
      'margin: 0; transform: skewY(45deg); transform-origin: 0 0; width: min-content">LongerFirstWord Short</p>' +
      '</div>',
    text: 'faded skewed wrapped text under a perspective ancestor'
  }
]

const BLACK_GROUND =
  '<div style="background: #000; height: 120px; left: 0; position: fixed; top: 0; width: 300px"></div>'
const whiteTextAt = (top: number): string =>
  '<p id="under" style="background: linear-gradient(transparent, transparent); color: #fff; ' +
  `left: 0; margin: 0; position: fixed; top: ${top}px">Text</p>`
const WHITE_TEXT = whiteTextAt(44)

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
// #333 ground, whose line box a passing text meets.
const OVERFLOWING =
  '<div style="background: #333; height: 120px; left: 40px; position: absolute; top: 0; width: 8px"></div>' +
  '<p id="under" style="background: linear-gradient(transparent, transparent); color: #000; left: 0; ' +
  'margin: 0; position: absolute; top: 0; white-space: nowrap; width: 30px">Text that runs past its box' +
  '<svg height="1" width="1" style="left: 0; overflow: visible; position: absolute; top: 0">' +
  '<rect fill="#000" height="8" width="8" x="40"/></svg></p>' +
  '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 55px; margin: 0; ' +
  'position: absolute; top: 0">Text over the end of the first</p>'
// Sets a text in `color` inside a span that its paragraph on #333 cuts short
// with an ellipsis the paragraph draws, the span's 8px letter spacing keeping
// each glyph's edge clear of the ellipsis. The paragraph takes the declarations
// `box` lists, which hold its line to 80px.
const ellipsized = (color: string, box = 'width: 80px'): string =>
  '<p style="background: linear-gradient(#333, #333); color: #000; font: 16px/20px monospace; margin: 0; ' +
  `overflow: hidden; text-overflow: ellipsis; white-space: nowrap; ${box}">` +
  `<span id="under" style="color: ${color}; letter-spacing: 8px">${'M'.repeat(20)}</span></p>`
// Sets a black text on #333 below the fold of a 100px scroll container whose
// top `strip` pixels a sticky white strip covers, with room below the text to
// scroll it up to that edge, where the strip hides it.
const underStrip = (strip: number): string =>
  '<div style="height: 100px; overflow: auto; width: 200px">' +
  `<div style="background: #fff; height: ${strip}px; position: sticky; top: 0"></div>` +
  '<div style="height: 200px"></div>' +
  '<p id="under" style="background: linear-gradient(#333, #333); color: #000; ' +
  'font: 16px/20px monospace; margin: 0; width: min-content">Text</p>' +
  '<div style="height: 200px"></div></div>'
// Sets a black text `content` in a 100px scroll container, `down` pixels below
// a sticky white strip `strip` pixels tall at the container's top edge, with
// room below the text to scroll it up to that edge. The container draws the
// bands `ground` lists on its own box, where they stay while its content
// scrolls under them.
const overBands = (down: number, ground: string, content = 'Text', strip = 0): string =>
  `<div style="background: linear-gradient(${ground}); height: 100px; overflow: auto; width: 200px">` +
  (strip ? `<div style="background: #fff; height: ${strip}px; position: sticky; top: 0"></div>` : '') +
  `<div style="height: ${down}px"></div>` +
  `<p id="under" style="color: #000; font: 16px/20px monospace; margin: 0; width: min-content">${content}</p>` +
  '<div style="height: 200px"></div></div>'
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
  // Both strokes extend 20px on either side of a line 6px above the white
  // text. In the second case, the same element sets both zoom and scale.
  ...[
    { name: 'a fixed text over a scaled-down stroke', zoom: 1 },
    { name: 'a fixed text over a stroke under both scale and zoom', zoom: 10 }
  ].map(({ name, zoom }) => ({
    expected: '#under at 1.09:1',
    html:
      BLACK_GROUND +
      '<div id="over" style="background: linear-gradient(#fff, #fefefe); color: #000; ' +
      `font-size: ${160 / zoom}px; left: 0; line-height: 1.5; position: fixed; top: 0; ` +
      `transform: scale(.1); transform-origin: 0 0; width: ${1000 / zoom}px; zoom: ${zoom}">Label` +
      '<svg height="1" width="1" style="left: 0; overflow: visible; position: absolute; top: 0">' +
      `<path d="M0 ${380 / zoom}h${1500 / zoom}" stroke="#f5f5f5" stroke-width="${400 / zoom}"/></svg></div>` +
      WHITE_TEXT,
    name
  })),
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
  // The label ends at 36px. The 40px, double, and wavy underlines reach
  // the white text more than one line thickness below that edge.
  ...[
    { line: '24px', name: 'a thick underline', top: 44 },
    { line: '40px', name: 'an underline separated from its box by a gap', top: 77 },
    { line: 'double 16px', name: 'a double underline', top: 53 },
    { line: 'wavy 10px', name: 'a wavy underline', top: 47 },
    { line: '120%', name: 'an underline with a percentage thickness', top: 44 }
  ].map(({ line, name, top }) => ({
    expected: '#under at 1.09:1',
    html:
      BLACK_GROUND +
      '<p id="over" style="background: linear-gradient(#fff, #fefefe); color: #000; font-size: 20px; ' +
      `left: 0; line-height: 1.4; margin: 0; position: fixed; text-decoration: underline ${line} #f5f5f5; ` +
      'text-decoration-skip-ink: none; top: 8px">Label</p>' +
      whiteTextAt(top),
    name: `a fixed text over ${name}`
  })),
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
    expected: '#under at 1.66:1',
    html: OVERFLOWING,
    name: 'a text past its element'
  },
  {
    expected: '#under at 1.66:1',
    html: `<style>#under::before { content: ""; position: absolute }</style>${OVERFLOWING}`,
    name: 'a text past its element drawing a positioned pseudo-element'
  },
  {
    expected: '#under at 1.66:1',
    html: `<style>#under + p::before { content: ""; position: absolute }</style>${OVERFLOWING}`,
    name: 'a text past its element beside one drawing a positioned pseudo-element'
  },
  {
    // A white text on black over the light blocks a passing text draws in a
    // static `::after`, whose `transform` carries them past the passing text's
    // box, blocks that stay drawn in the capture hiding both texts.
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
  },
  {
    // A white text on black over the light underline a passing text draws past
    // its 48px box, across the words its `::after` adds.
    expected: '#under at 1.09:1',
    html:
      '<style>#over::after { content: " and words past its box" }</style>' +
      BLACK_GROUND +
      '<p id="over" style="background: linear-gradient(#fff, #fefefe); color: #000; font-size: 20px; ' +
      'left: 0; line-height: 1; margin: 0; position: absolute; text-decoration: underline 24px #f5f5f5; ' +
      'text-decoration-skip-ink: none; top: 8px; white-space: nowrap; width: 48px">Label</p>' +
      '<p id="under" style="background: linear-gradient(transparent, transparent); color: #fff; ' +
      'left: 100px; line-height: 1; margin: 0; position: absolute; top: 31px">Text</p>',
    name: 'a text over the underline of the words a pseudo-element adds to another'
  },
  {
    // A black text on black whose line runs under a #888 mark, drawn by a
    // nested text the audit reads on its own through an SVG it does not read.
    expected: '#under at 0.00:1',
    html:
      '<div style="background: #000; height: 40px; left: 0; position: absolute; top: 0; width: 300px"></div>' +
      '<p id="under" style="background: linear-gradient(#000, #000); color: #000; left: 0; margin: 0; ' +
      'position: absolute; top: 0; white-space: nowrap; width: 48px">Text that runs past its box' +
      '<span style="background: #fff; color: #555; left: 80px; position: absolute; top: 60px">Text' +
      '<svg height="1" width="1" style="left: 0; overflow: visible; position: absolute; top: 0">' +
      '<rect fill="#888" height="16" width="40" y="-60"/></svg></span></p>',
    name: 'a text whose line crosses unread paint inside a nested text'
  },
  {
    // A wrapped black text whose first line sits on white and whose second
    // line wraps onto a #333 ground at 1.66:1.
    expected: '#under at 1.66:1',
    html:
      '<div style="background: #333; height: 24px; left: 0; position: absolute; top: 20px; width: 200px"></div>' +
      '<p id="under" style="background: linear-gradient(transparent, transparent); color: #000; font-size: 16px; ' +
      'left: 0; line-height: 20px; margin: 0; position: absolute; top: 0; width: min-content">First Second</p>' +
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 220px; margin: 0; ' +
      'position: absolute; top: 0">Text apart from the first</p>',
    name: 'a wrapped text whose second line falls onto a dark ground'
  },
  {
    // A wrapped black text whose first line sits on white and whose second
    // line wraps onto a black ground where it changes no pixel.
    expected: '#under at 0.00:1',
    html:
      '<div style="background: #000; height: 24px; left: 0; position: absolute; top: 20px; width: 200px"></div>' +
      '<p id="under" style="background: linear-gradient(transparent, transparent); color: #000; font-size: 16px; ' +
      'left: 0; line-height: 20px; margin: 0; position: absolute; top: 0; width: min-content">First Second</p>' +
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 220px; margin: 0; ' +
      'position: absolute; top: 0">Text apart from the first</p>',
    name: 'a wrapped text whose second line disappears onto a black ground'
  },
  {
    // A faded black text in a fixed 20px box with visible overflow whose
    // second line wraps past the box onto a #333 ground at 1.61:1.
    expected: '#under at 1.61:1',
    html:
      '<div style="background: #333; height: 24px; left: 0; position: absolute; top: 20px; width: 200px"></div>' +
      '<div style="opacity: .9">' +
      '<p id="under" style="background: linear-gradient(transparent, transparent); color: #000; font-size: 16px; ' +
      'height: 20px; left: 0; line-height: 20px; margin: 0; overflow: visible; position: absolute; top: 0; ' +
      'width: min-content">First Second</p></div>' +
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 220px; margin: 0; ' +
      'position: absolute; top: 0">Text apart from the first</p>',
    name: 'a faded text whose wrapped second line overflows its fixed height'
  },
  {
    // A text whose negative letter-spacing collapses its inline box to zero
    // width inside a non-zero element produces a zero-area client rect that
    // must be filtered rather than passed as a zero-sized clip.
    expected: '#under at 0.00:1',
    html:
      '<p id="under" style="background: linear-gradient(#fff, #fefefe); color: #000; height: 20px; ' +
      'left: 0; letter-spacing: -2em; margin: 0; position: absolute; top: 0; width: 100px">Text</p>' +
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 220px; margin: 0; ' +
      'position: absolute; top: 0">Text apart from the first</p>',
    name: 'a text whose client rect has zero area'
  },
  {
    // A faded wrapped black text whose first line sits on white and whose
    // second line wraps onto a black ground where it changes no pixel.
    expected: '#under at 0.00:1',
    html:
      '<div style="background: #000; height: 24px; left: 0; position: absolute; top: 20px; width: 200px"></div>' +
      '<div style="opacity: .9">' +
      '<p id="under" style="background: linear-gradient(transparent, transparent); color: #000; font-size: 16px; ' +
      'left: 0; line-height: 20px; margin: 0; position: absolute; top: 0; width: min-content">First Second</p></div>' +
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 220px; margin: 0; ' +
      'position: absolute; top: 0">Text apart from the first</p>',
    name: 'a faded wrapped text whose second line disappears onto a black ground'
  },
  // A wrapped black text under `skewY(45deg)` whose first line sits on white
  // and whose second line falls onto a skewed black ground. With the longer
  // second line, the pixels the first line changes fall inside the second
  // line's axis-aligned bounding box. With the shorter one, the second line's
  // bounding box lies inside the first line's.
  ...[
    { line: 'second line', text: 'First Second' },
    { line: 'shorter second line', text: 'LongerFirstWord Short' }
  ].map(({ line, text }) => ({
    expected: '#under at 0.00:1',
    html:
      '<div style="background: #000; height: 40px; left: 0; position: absolute; top: 20px; ' +
      'transform: skewY(45deg); transform-origin: 0 0; width: 200px"></div>' +
      '<p id="under" style="background: linear-gradient(transparent, transparent); color: #000; font-size: 16px; ' +
      'left: 0; line-height: 20px; margin: 0; position: absolute; top: 0; transform: skewY(45deg); ' +
      `transform-origin: 0 0; width: min-content">${text}</p>` +
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 220px; margin: 0; ' +
      'position: absolute; top: 0">Text apart from the first</p>',
    name: `a skewed wrapped text whose ${line} disappears onto a black ground`
  })),
  {
    // A faded gray text below the visible fold of an initially unscrolled
    // scroll container, holding 3.71:1 on white once scrolled into view.
    expected: '#under at 3.71:1',
    html:
      '<div style="height: 40px; overflow: auto; width: 200px"><div style="height: 80px"></div>' +
      '<div style="opacity: .9">' +
      '<p id="under" style="background: linear-gradient(#fff, #fefefe); color: #767676; margin: 0">Text</p>' +
      '</div></div>' +
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 220px; margin: 0; ' +
      'position: absolute; top: 0">Text apart from the first</p>',
    name: 'a faded text below the fold of an unscrolled scroll container'
  },
  {
    // A stroke under a shrinking SVG transform whose `non-scaling-stroke`
    // keeps its 40px width unscaled so it still reaches the white text below.
    expected: '#under at 1.09:1',
    html:
      BLACK_GROUND +
      '<div id="over" style="background: linear-gradient(#fff, #fefefe); color: #000; font-size: 16px; left: 0; ' +
      'line-height: 1.5; position: fixed; top: 0; width: 100px">Label' +
      '<svg height="1" width="1" style="left: 0; overflow: visible; position: absolute; top: 0">' +
      '<g transform="scale(.1)">' +
      '<path d="M0 380h1500" stroke="#f5f5f5" stroke-width="40" vector-effect="non-scaling-stroke"/>' +
      '</g></svg></div>' +
      WHITE_TEXT,
    name: 'a fixed text over a non-scaling stroke under a shrinking SVG transform'
  },
  {
    // A percentage `stroke-width` (`100%` on a 40x40 SVG -> 40px) under a
    // shrinking SVG transform with `non-scaling-stroke` reaches the white text below.
    expected: '#under at 1.09:1',
    html:
      BLACK_GROUND +
      '<div id="over" style="background: linear-gradient(#fff, #fefefe); color: #000; font-size: 16px; left: 0; ' +
      'line-height: 1.5; position: fixed; top: 0; width: 100px">Label' +
      '<svg height="40" width="40" style="left: 0; overflow: visible; position: absolute; top: 0">' +
      '<g transform="scale(.1)">' +
      '<path d="M0 380h1500" stroke="#f5f5f5" stroke-width="100%" vector-effect="non-scaling-stroke"/>' +
      '</g></svg></div>' +
      WHITE_TEXT,
    name: 'a fixed text over a percentage non-scaling stroke under a shrinking SVG transform'
  },
  {
    // A three-line paragraph in a one-line scroll container whose initially
    // visible first line sits on #333 at 1.66:1 while its second and third
    // lines sit on white.
    expected: '#under at 1.66:1',
    html:
      '<div style="height: 20px; overflow: auto; width: 200px">' +
      '<p id="under" style="background: linear-gradient(#333 0 20px, #fff 20px 60px); color: #000; font-size: 16px; ' +
      'line-height: 20px; margin: 0; width: min-content">First Second Third</p></div>' +
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 220px; margin: 0; ' +
      'position: absolute; top: 0">Text apart from the first</p>',
    name: 'a three-line paragraph in a one-line scroll container whose first line fails'
  },
  ...[2, 0.5].map(scale => ({
    expected: '#under at 1.66:1',
    html:
      `<div style="height: 20px; overflow: auto; transform: scale(${scale}); transform-origin: 0 0; width: 200px">` +
      '<p id="under" style="background: linear-gradient(#fff 30px, #333 30px 40px, #fff 40px); color: #000; ' +
      'font: 16px/20px monospace; margin: 0; width: min-content">First Second Third Fourth</p></div>',
    name: `a failing middle line in a scroll container at scale ${scale}`
  })),
  {
    expected: '#under at 1.66:1',
    html:
      '<div style="border-bottom: 24px solid white; height: 20px; overflow: auto; width: 200px">' +
      '<p id="under" style="background: linear-gradient(#fff 20px, #333 20px); color: #000; ' +
      'font: 16px/20px monospace; margin: 0; width: min-content">First Second</p></div>',
    name: 'a failing second line behind the bottom border of a scroll container'
  },
  {
    expected: '#under at 1.66:1',
    html:
      '<div style="overflow: auto; width: 80px">' +
      '<p id="under" style="background: linear-gradient(to right, #fff 170px, #333 170px 205px, #fff 205px); ' +
      'color: #000; font: 16px/20px monospace; margin: 0; white-space: nowrap; width: max-content">' +
      `${'M'.repeat(36)}</p></div>`,
    name: 'an unwrapped line with low contrast only in the middle of its horizontal overflow'
  },
  {
    // A fixed two-line paragraph whose first line sits entirely above the
    // viewport while its visible second line holds 4.44:1 on the #fefefe end
    // of the gradient.
    expected: '#under at 4.44:1',
    html:
      '<p id="under" style="background: linear-gradient(#fff, #fefefe); color: #777; font-size: 16px; left: 0; ' +
      'line-height: 20px; margin: 0; position: fixed; top: -20px; width: min-content">First Second</p>' +
      '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 220px; margin: 0; ' +
      'position: fixed; top: 0">Text apart from the first</p>',
    name: 'a fixed two-line paragraph whose first line sits above the viewport'
  },
  {
    // A black text on #333 whose run an ellipsis cuts short, which changes
    // pixels only ahead of the ellipsis its paragraph draws.
    expected: '#under at 1.66:1',
    html: ellipsized('#000'),
    name: 'a text an ellipsis cuts short'
  },
  {
    // A #333 text on its own #333 ground whose run an ellipsis cuts short, so
    // it changes no pixel ahead of the ellipsis either.
    expected: '#under at 0.00:1',
    html: ellipsized('#333'),
    name: 'a text an ellipsis cuts short that changes no pixel'
  },
  // A black text on #333 whose run an ellipsis cuts short in a paragraph set
  // aslant or vertically, where the bounds of the run and of its part ahead of
  // the ellipsis differ in top or bottom.
  ...[
    { box: 'transform: skewY(10deg); width: 80px', set: 'skewed' },
    { box: 'transform: rotate(-6deg); width: 80px', set: 'tilted' },
    { box: 'transform: rotate(90deg); width: 80px', set: 'quarter-turned' },
    { box: 'height: 80px; writing-mode: vertical-rl', set: 'vertical' }
  ].map(({ box, set }) => ({
    expected: '#under at 1.66:1',
    html: `<div style="padding: 80px">${ellipsized('#000', box)}</div>`,
    name: `a ${set} text an ellipsis cuts short`
  })),
  {
    // A text on #333 that the strip at its scroll container's top edge hides
    // once scrolled to that edge, read at the center of the container instead.
    expected: '#under at 1.66:1',
    html: underStrip(30),
    name: 'a text in a scroll container hidden at its edge by a sticky strip'
  },
  {
    // A text a sticky strip as tall as its scroll container hides at every
    // offset, the center included, so it changes no pixel.
    expected: '#under at 0.00:1',
    html: underStrip(100),
    name: 'a text in a scroll container hidden at every offset by a sticky strip'
  },
  {
    // A text in view 70px down its scroll container, on the black band the
    // container draws below 60px, which the white band at the container's
    // center would hold at 21:1.
    expected: '#under at 0.00:1',
    html: overBands(70, '#fff 60%, #000 60%'),
    name: 'a text in view on a band of its scroll container in its own color'
  },
  {
    // A text below the fold that scrolls first to its container's top edge,
    // onto the black band the container draws above 40px.
    expected: '#under at 0.00:1',
    html: overBands(150, '#000 40%, #fff 40%'),
    name: 'a text below the fold that scrolls first onto a band in its own color'
  },
  {
    // A two-line text whose first line the strip hides at its container's top
    // edge while its second line shows on the black band below the strip.
    expected: '#under at 0.00:1',
    html: overBands(200, '#fff 20px, #000 20px 40px, #fff 40px', 'First Second', 20),
    name: 'a text whose second line shows on a band in its own color below a sticky strip'
  },
  {
    // A two-line text whose first line the strip hides at its container's top
    // edge while the top of its second line shows on the #333 band below the
    // strip, which the white band at the container's center holds at 21:1.
    expected: '#under at 1.66:1',
    html: overBands(200, '#fff 20px, #333 20px 30px, #fff 30px', 'First Second', 20),
    name: 'a text whose second line shows on a band near its own color below a sticky strip'
  },
  {
    // A two-line text on #333 whose first line the strip hides at its
    // container's top edge while its second line shows below the strip, both
    // lines read at the center of the container instead.
    expected: '#under at 1.66:1',
    html: overBands(200, '#333, #333', 'First Second', 20),
    name: 'a text whose first line alone a sticky strip hides at its edge'
  }
]
// Sets two texts `top` pixels down whose line boxes meet.
const crossing = (top: number): string =>
  '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 0; margin: 0; ' +
  `position: absolute; top: ${top}px">Text that runs under another</p>` +
  '<p style="background: linear-gradient(#fff, #fefefe); color: #000; left: 80px; margin: 0; ' +
  `position: absolute; top: ${top}px">Text that covers the first</p>`
// Sets two texts apart, each opening on a stroked icon.
const STROKED = onGradient(
  'color: #000',
  '<svg fill="none" height="16" stroke="currentColor" stroke-width="2" viewBox="0 0 24 24" width="16">' +
    '<path d="M4 12h16"/></svg>Text'
).repeat(2)
// The screenshots each set of texts takes, one as drawn and one more for each
// part hidden together.
const CAPTURED = [
  { captures: 3, html: COVERED, name: 'two fixed texts whose line boxes meet' },
  { captures: 3, html: `${crossing(0)}${crossing(400)}`, name: 'two pairs of texts whose line boxes meet' },
  { captures: 2, html: STROKED, name: 'two texts holding a stroked icon' },
  {
    captures: 2,
    html: onGradient('color: #000; text-decoration: underline 1px').repeat(2),
    name: 'two texts with separate underlines'
  },
  {
    captures: 2,
    html: `<style>p::before { content: "\\2022" }</style>${onGradient('color: #000').repeat(2)}`,
    name: 'two texts drawing a pseudo-element'
  },
  {
    captures: 0,
    html:
      '<p id="under" style="background: linear-gradient(#fff, #fefefe); color: #000; height: 20px; ' +
      'left: 0; letter-spacing: -2em; margin: 0; position: absolute; top: 0; width: 100px">Text</p>',
    name: 'a text whose client rect has zero area'
  }
]

let browser: Browser
let context: BrowserContext

beforeAll(async () => {
  browser = await connect('chromium')
  context = await bundleContext(browser, { colorScheme: SCHEME, viewport: WIDE })
  await prepareAxe(context)
})

afterAll(() => browser?.close())

// Loads the page in the project's scheme and returns what the audit finds once
// its color transitions settle.
const audited = (file: string): Promise<Finding[]> =>
  open(context, file, async page => {
    await page.waitForFunction(dark => document.documentElement.classList.contains('dark') === dark, SCHEME === 'dark')
    await page.evaluate(async () => {
      const transitions = document.getAnimations().filter(animation => animation instanceof CSSTransition)
      await Promise.allSettled(transitions.map(transition => transition.finished))
    })
    return audit(page)
  })

// Returns what `measure` reads from a page holding `html` alone, on the white
// ground a blank page drops for a dark one in the dark scheme.
async function rendered<T>(html: string, measure: (page: Page) => Promise<T>): Promise<T> {
  const page = await context.newPage()
  try {
    await page.setContent(`<style>:root { background: #fff }</style><main>${html}</main>`)
    return await measure(page)
  } finally {
    await page.close()
  }
}

it('finds the built pages', () => {
  expect(PAGES, 'the sweep reads the bundle `mise run site:press` builds').toContain('reference/kit.html')
})

it('keeps the audit media settings when another suite connects', async () => {
  await open(context, 'index.html', async page => {
    const peer = await connect('chromium')
    try {
      const matches = await page.evaluate(
        scheme => matchMedia(`(prefers-color-scheme: ${scheme}) and (prefers-reduced-motion: reduce)`).matches,
        SCHEME
      )
      expect(matches).toBe(true)
    } finally {
      await peer.close()
    }
  })
})

describe(`the built pages in the ${SCHEME} scheme`, () => {
  it.concurrent.for(PAGES)('%s has no axe violations', async (file, { expect }) => {
    await expect(audited(file)).resolves.toStrictEqual([])
  })
})

describe(`the pixel fallback in the ${SCHEME} scheme`, () => {
  it.concurrent.for(FALLBACK)('reads $text as failing: $fails', async ({ fails, html }, { expect }) => {
    const findings = await rendered(html, page => audit(page, { runOnly: ['color-contrast'] }))
    expect(findings.length > 0).toBe(fails)
  })

  it.concurrent.for(BATCHED)(
    'reads $name at the ratio its own capture holds',
    async ({ expected, html }, { expect }) => {
      await rendered(html, async page => {
        const alone = await audit(page, { runOnly: ['color-contrast'], scope: '#under' })
        expect(alone).toStrictEqual([{ id: 'color-contrast', targets: [expected] }])
        await expect(audit(page, { runOnly: ['color-contrast'] })).resolves.toStrictEqual(alone)
      })
    }
  )

  it.for(CAPTURED)('reads $name from $captures captures', async ({ captures, html }) => {
    await rendered(html, async page => {
      const screenshot = vi.spyOn(page, 'screenshot')
      await audit(page, { runOnly: ['color-contrast'] })
      expect(screenshot).toHaveBeenCalledTimes(captures)
    })
  })

  it('removes contrast markers and styles between scoped audits', async () => {
    await rendered(onGradient('color: #777') + onGradient('color: #111'), async page => {
      const styles = page.locator('style')
      const before = await styles.count()
      for (const scope of ['p:first-child', 'p:last-child']) {
        const findings = await audit(page, { runOnly: ['color-contrast'], scope })
        expect(findings).toHaveLength(scope === 'p:first-child' ? 1 : 0)
        const markers = ['', '-bare', '-kept', '-read', '-under'].map(suffix => `[data-ground${suffix}]`)
        await expect(page.locator(markers.join(', ')).count()).resolves.toBe(0)
        await expect(styles.count()).resolves.toBe(before)
      }
    })
  })

  it('reads the far end of a scaled line and restores its horizontal scroll offset', async () => {
    const html =
      '<div style="transform: scale(1.5); transform-origin: 0 0">' +
      '<div id="scroller" style="border: 8px solid white; overflow: auto; scroll-behavior: smooth; width: 80px">' +
      '<p id="under" style="background: linear-gradient(to right, #fff calc(100% - 24px), #333 0); ' +
      'color: #000; font: 16px/20px monospace; margin: 0; white-space: nowrap; width: max-content">' +
      `${'M'.repeat(36)}</p></div></div>`
    await rendered(html, async page => {
      const scroller = page.locator('#scroller')
      await scroller.evaluate(node => node.scrollTo({ behavior: 'instant', left: 37 }))
      const findings = await audit(page, { runOnly: ['color-contrast'] })
      expect(findings).toStrictEqual([{ id: 'color-contrast', targets: ['#under at 1.66:1'] }])
      await expect(scroller.evaluate(node => node.scrollLeft)).resolves.toBe(37)
    })
  })

  it('restores smooth scroll containers immediately after capturing scrollable lines', async () => {
    const html =
      '<div id="scroller" style="height: 20px; overflow: auto; scroll-behavior: smooth; width: 200px">' +
      '<p id="under" style="background: linear-gradient(#fff 0 40px, #333 40px 60px); color: #000; ' +
      'font-size: 16px; line-height: 20px; margin: 0; width: min-content">First Second Third</p></div>'
    await rendered(html, async page => {
      await page.evaluate(() => {
        document.querySelector('#scroller')!.scrollTo({ behavior: 'instant', left: 0, top: 20 })
      })
      const findings = await audit(page, { runOnly: ['color-contrast'] })
      expect(findings).toStrictEqual([{ id: 'color-contrast', targets: ['#under at 1.66:1'] }])
      const restored = await page.evaluate(() => {
        const scroller = document.querySelector('#scroller')!
        return { left: scroller.scrollLeft, top: scroller.scrollTop, windowX: window.scrollX, windowY: window.scrollY }
      })
      expect(restored).toStrictEqual({ left: 0, top: 20, windowX: 0, windowY: 0 })
    })
  })
})

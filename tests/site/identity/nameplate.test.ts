import fs from 'node:fs'
import path from 'node:path'

import { publicDir, repoRoot } from '../../../site/.vitepress/lib/shared/paths'

const MOVING = /@media \(prefers-reduced-motion:no-preference\)\{((?:[^{}]*\{[^{}]*\})*)\}/

const names = (css: string, pattern: RegExp): string[] => [...css.matchAll(pattern)].map(([, name]) => name).toSorted()
const nameplate = fs.readFileSync(path.join(publicDir(import.meta.url), 'nameplate.svg'), 'utf8')
const readme = fs.readFileSync(path.join(repoRoot(import.meta.url), '.github/README.md'), 'utf8')

describe('the README nameplate', () => {
  it('gives every animated class keyframes of its own', () => {
    const [, moving] = nameplate.match(MOVING)!
    const animated = names(moving, /animation(?:-name)?:([a-z]\w*)/g)
    expect(animated.length).toBeGreaterThan(0)
    expect(animated).toStrictEqual(names(nameplate, /@keyframes (\w+)/g))
  })

  it('moves only where reduced motion is not asked for', () => {
    expect(nameplate.replace(MOVING, '')).not.toMatch(/animation|<animate|<set\b/)
  })

  it('carries its accessible name in the README', () => {
    expect(readme).toMatch(/<img src="[^"]*nameplate\.svg" alt="Prose, a Python typesetter for the reader\."/)
  })
})

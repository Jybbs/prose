import type { MarkdownIt } from 'markdown-it'

import { isInert, isPlainTerms } from '../markdown/inert-env.ts'
import { replaceTextTokens } from '../markdown/token-split.ts'
import { walkBodyInlines } from '../markdown/walk.ts'
import { wordBounded } from '../markdown/word-bounded.ts'

export function glossaryPlugin(
  phraseToSlug: ReadonlyMap<string, string>,
  hrefBySlug: ReadonlyMap<string, string>
): (md: MarkdownIt) => void {
  if (phraseToSlug.size === 0) {
    throw new Error('glossaryPlugin received an empty phrase map')
  }

  const phrases = [...phraseToSlug.keys()].toSorted((a, b) => b.length - a.length)
  const pattern = wordBounded(phrases.map(p => RegExp.escape(p)).join('|'))

  return function plugin(md: MarkdownIt): void {
    md.core.ruler.after('inline', 'glossary-decorate', state => {
      const seen = (state.env.seenGlossarySlugs ??= new Set()) as Set<string>
      walkBodyInlines(state, (block, children) => {
        block.children = replaceTextTokens(
          children,
          state.Token,
          pattern,
          (match, child) => {
            const phrase = match[1]
            const slug = phraseToSlug.get(phrase)!
            if (seen.has(slug)) return null
            seen.add(slug)
            const term = new state.Token('glossary_term', '', 0)
            term.content = phrase
            term.meta = { slug }
            term.level = child.level
            return [term]
          },
          { skipInsideLinks: true }
        )
      })
    })

    md.renderer.rules.glossary_term = (tokens, idx, _options, env) => {
      const t = tokens[idx]
      const rawSlug = t.meta?.slug as string
      const slug = md.utils.escapeHtml(rawSlug)
      const display = md.utils.escapeHtml(t.content)
      if (!isInert(env)) return `<GlossaryTerm slug="${slug}">${display}</GlossaryTerm>`
      if (isPlainTerms(env)) return display
      const href = hrefBySlug.get(rawSlug)
      const shape = `class="glossary-anchor underline-draw" data-term="${slug}"`
      return href === undefined
        ? `<span ${shape}>${display}</span>`
        : `<a ${shape} href="${md.utils.escapeHtml(href)}">${display}</a>`
    }
  }
}

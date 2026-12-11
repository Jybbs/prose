import type { DecorationItem } from '@shikijs/types'

import { codeHighlighter } from '../markdown/highlighter.ts'
import { SHIKI_COLOR_REPLACEMENTS, SHIKI_THEMES } from './constants.ts'
import { tracked }                                from './page-work.ts'

// Highlights a code string to dual-theme HTML through the shared client
// highlighter, carrying optional shiki decorations so a runtime surface
// paints the same lint squiggles the fixture pages render.
export function highlight(
  code         : string,
  lang         : 'python' | 'toml',
  decorations ?: readonly DecorationItem[]
): Promise<string> {
  return tracked(async () => {
    const highlighter = await codeHighlighter()
    return highlighter.codeToHtml(code, {
      colorReplacements : SHIKI_COLOR_REPLACEMENTS,
      decorations       : decorations ? [...decorations] : [],
      lang,
      themes            : SHIKI_THEMES
    })
  })
}

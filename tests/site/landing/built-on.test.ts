// @vitest-environment happy-dom
import { mount } from '@vue/test-utils'

import { ToolIcon } from '../../../site/.vitepress/kit'
import { BuiltOn } from '../../../site/.vitepress/theme/components/landing/BuiltOn'
import { rendersAccessibly } from '../axe'

import type loader from '../../../site/.vitepress/lib/shared/tools.data'

vi.mock('../../../site/.vitepress/lib/shared/tools.data', async importOriginal => ({
  data: await (await importOriginal<{ default: typeof loader }>()).default.load([])
}))

describe('BuiltOn', () => {
  it('links each credit to its tool with its mark in a medallion', () => {
    const w = mount(BuiltOn)
    const hrefs = w.findAll('a.built-on-card').map(card => card.attributes('href'))
    expect(hrefs).toContain('https://mise.jdx.dev/')
    expect(w.findAll('a.built-on-card .medallion svg')).toHaveLength(hrefs.length)
    expect(w.findAllComponents(ToolIcon).map(icon => icon.props('slug'))).toStrictEqual([
      'github',
      'rust',
      'uv',
      'mise',
      'ruff'
    ])
  })

  rendersAccessibly(() => mount(BuiltOn).html())
})

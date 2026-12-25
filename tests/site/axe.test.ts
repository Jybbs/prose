import { AXE_TIMEOUT_MS, expectAccessible, shardPages } from './axe'

const PAGES = ['a.html', 'b.html', 'c.html']

it(
  'counts duplicate banners only when both panels are visible',
  async () => {
    const first = '<div><header>First</header></div>'
    const second = '<header>Second</header>'
    await expect(expectAccessible(`${first}<div>${second}</div>`)).rejects.toMatchObject({
      actual: expect.arrayContaining([expect.objectContaining({ id: 'landmark-no-duplicate-banner' })])
    })
    await expectAccessible(`${first}<div hidden>${second}</div>`)
  },
  AXE_TIMEOUT_MS
)

it.each(['', '0/2', '1/0', '1/2/3', '2', '3/2', 'foo'])('refuses %j as a share of the pages', share => {
  expect(() => shardPages(PAGES, share)).toThrow(`PROSE_AXE_SHARD is "${share}"`)
})

it('reads every page where no share is named', () => {
  expect(shardPages(PAGES)).toStrictEqual(PAGES)
})

it('gives each page to one share', () => {
  expect(['1/2', '2/2'].map(share => shardPages(PAGES, share))).toStrictEqual([['a.html', 'c.html'], ['b.html']])
})

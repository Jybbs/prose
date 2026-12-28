import { AXE_TIMEOUT_MS, expectAccessible } from './axe'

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

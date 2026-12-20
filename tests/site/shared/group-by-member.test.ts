import { groupByMember } from '../../../site/.vitepress/lib/shared/group-by-member'

const MEMBERS = ['a', 'b', 'c'] as const

describe('groupByMember', () => {
  it('groups each item under the key it yields', () => {
    const out = groupByMember(
      [
        { id: 1, tag: 'a' },
        { id: 2, tag: 'a' }
      ],
      i => i.tag,
      MEMBERS
    )
    expect(out.a.map(i => i.id)).toStrictEqual([1, 2])
  })

  it('gives a member no item names an empty list rather than undefined', () => {
    const out = groupByMember([{ id: 1, tag: 'a' }], i => i.tag, MEMBERS)
    expect(out.b).toStrictEqual([])
    expect(out.c).toStrictEqual([])
  })

  it('returns an entry per member from an empty input', () => {
    const out = groupByMember([], (i: { tag: 'a' | 'b' | 'c' }) => i.tag, MEMBERS)
    expect({ ...out }).toStrictEqual({ a: [], b: [], c: [] })
  })
})

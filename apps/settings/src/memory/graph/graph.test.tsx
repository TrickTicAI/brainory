import { describe, expect, it, vi } from 'vitest'
import { MemoryClient } from '../client'
import { graphPage, mergeGraph, validateGraph, mergeSurvivor } from './client'
import { emptyGraph, type Entity, type GraphPage } from './types'
import { buildNodes, focusRing, kindSeries, neighbourhoods, placeLabels, weeklyCounts } from './layout'
const entity = (i: number): Entity => ({
  id: `e${i}`,
  canonical_name: `Entity ${i}`,
  kind: 'service',
  scope_type: 'project',
  scope_id: 'project-a',
  item_count: 1,
})
const page = (start: number, count: number): GraphPage => ({
  entities: Array.from({ length: count }, (_, i) => entity(start + i)),
  page: { has_more: true, next_cursor: String(start + count) },
})
describe('bounded graph', () => {
  it('continues selection at only the confirmed merge survivor', () => {
    expect(mergeSurvivor({ id: 'survivor' }, 'survivor')).toBe('survivor')
    expect(mergeSurvivor({ entity: entity(1) }, 'e1')).toBe('e1')
    expect(mergeSurvivor({ id: 'another-scope' }, 'survivor')).toBeUndefined()
    expect(mergeSurvivor(undefined, 'survivor')).toBeUndefined()
    expect(mergeGraph(emptyGraph, { ...page(0, 1), limited: true }).capped).toBe(true)
  })
  it.each([50, 500, 5000])(
    'bounds nodes in a %i-source fixture and drops edges to unloaded endpoints',
    (size) => {
      let graph = emptyGraph
      for (let start = 0; start < size; start += 100)
        graph = mergeGraph(graph, page(start, Math.min(100, size - start)))
      expect(graph.entities).toHaveLength(Math.min(300, size))
      expect(graph.capped).toBe(size > 300)
      graph = mergeGraph(graph, {
        ...page(0, 1),
        edges: [
          {
            id: 'hidden',
            source_entity_id: 'e0',
            target_entity_id: 'unauthorized',
            relation_kind: 'secret',
            confidence: 'confirmed',
            valid_from: '2026-01-01',
          },
        ],
      })
      expect(graph.edges).toEqual([])
    },
  )
  it('refuses oversized or invalid continuations instead of silently discarding pages', () => {
    expect(() => validateGraph(page(0, 101))).toThrow()
    expect(() => validateGraph({ ...page(0, 1), page: { has_more: true, next_cursor: null } })).toThrow()
    expect(() => validateGraph(undefined as unknown as GraphPage)).toThrow()
  })
  it('bounds neighborhoods to 49 one-hop edges and cancels through the shared client', async () => {
    const client = new MemoryClient('scope-a'),
      signal = new AbortController().signal
    const request = vi.spyOn(client, 'request').mockResolvedValue({ data: page(0, 10), status: 200 })
    await graphPage(client, { search: '', kind: '', workspace_id: 'workspace-a' }, signal, 'cursor-a', 'e0')
    const path = new URL(request.mock.calls[0][0], 'https://fixture.invalid')
    expect(path.searchParams.get('limit')).toBe('49')
    expect(path.searchParams.get('max_depth')).toBe('1')
    expect(path.searchParams.get('cursor')).toBe('cursor-a')
    expect(request.mock.calls[0][1]).toBe(signal)
  })
  it('keeps a kind on the same colour whatever the counts, and never cycles past seven', () => {
    expect(kindSeries('service', ['service', 'file'])).toBe(kindSeries('service', ['file', 'service', 'person', 'concept']))
    expect(kindSeries('concept')).not.toBe(kindSeries('service'))
    expect(kindSeries('a-kind-the-service-adds-later')).toBe(kindSeries('a-kind-the-service-adds-later'))
    const many = Array.from({ length: 9 }, (_, i) => `k${i}`)
    for (const k of many) expect(kindSeries(k, many)).toBeGreaterThanOrEqual(1)
    for (const k of many) expect(kindSeries(k, many)).toBeLessThanOrEqual(7)
  })
  it('places labels biggest first and never on top of each other', () => {
    const nodes = Array.from({ length: 30 }, (_, i) => ({ id: `n${i}`, x: (i % 5) * 20, y: Math.floor(i / 5) * 10, r: 4, weight: i, width: 60 }))
    const placed = [...placeLabels(nodes).entries()]
    expect(placed.length).toBeGreaterThan(0)
    expect(placed[0][0]).toBe('n29')
    for (const [a, boxA] of placed)
      for (const [b, boxB] of placed)
        if (a !== b) expect(boxA.x < boxB.x + boxB.w && boxA.x + boxA.w > boxB.x && boxA.y < boxB.y + boxB.h && boxA.y + boxA.h > boxB.y).toBe(false)
    expect(placeLabels(nodes, { always: ['n0'] }).has('n0')).toBe(true)
  })
  it('puts the focus in the middle with at most its strongest links on a ring, grouped by link kind', () => {
    const entities = Array.from({ length: 20 }, (_, i) => ({ ...entity(i), item_count: i + 1 }))
    const nodes = buildNodes(entities, new Map(), new Map())
    const byId = new Map(nodes.map((n) => [n.id, n]))
    const links = entities.slice(1).map((e, i) => ({ id: `l${i}`, source: 'e0', target: e.id,
      edge: { id: `l${i}`, source_entity_id: 'e0', target_entity_id: e.id, relation_kind: i % 2 ? 'uses' : 'calls', confidence: 'likely', valid_from: '2026-01-01' } }))
    const { targets, relation } = focusRing('e0', links, byId, [0, 0], 100, 8)
    expect(targets.get('e0')).toEqual([0, 0])
    expect(targets.size).toBe(9)
    expect(relation.size).toBe(8)
    expect([...relation.keys()]).toContain('e19')
    const kinds = [...targets.keys()].slice(1).map((id) => relation.get(id)!)
    expect(kinds).toEqual([...kinds].sort())
    for (const [id, [x, y]] of targets) if (id !== 'e0') expect(Math.hypot(x / 1.2, y)).toBeCloseTo(100, 0)
  })
  it('finds neighbourhoods in the links, biggest first, named after their busiest member', () => {
    const entities = Array.from({ length: 12 }, (_, i) => ({ ...entity(i), item_count: i }))
    const edges = [[0, 1], [1, 2], [2, 0], [3, 4], [4, 5], [5, 3], [3, 5], [6, 7]].map(([a, b], i) => ({
      id: `x${i}`, source_entity_id: `e${a}`, target_entity_id: `e${b}`, relation_kind: 'uses', confidence: 'likely', valid_from: '2026-01-01' }))
    const { of, names } = neighbourhoods(entities, edges)
    expect(of.get('e0')).toBe(of.get('e1'))
    expect(of.get('e3')).toBe(of.get('e5'))
    expect(of.get('e0')).not.toBe(of.get('e3'))
    expect(names[of.get('e3')!]).toBe('Entity 5')
    expect(neighbourhoods(entities, edges).of).toEqual(of)
  })
  it('counts links learned per week for the time slider, old ones in the first bar', () => {
    const now = Date.parse('2026-10-14T00:00:00Z')
    const edges = [0, 1, 1, 40].map((weeksAgo, i) => ({ id: `w${i}`, source_entity_id: 'a', target_entity_id: 'b', relation_kind: 'uses', confidence: 'likely',
      valid_from: new Date(now - weeksAgo * 7 * 86400000 - 3600000).toISOString() }))
    const weeks = weeklyCounts(edges, 26, now)
    expect(weeks).toHaveLength(26)
    expect(weeks.reduce((s, w) => s + w.count, 0)).toBe(4)
    expect(weeks[0].count).toBe(1)
    expect(weeks[25].count).toBe(1)
  })
})

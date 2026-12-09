import { describe, expect, it } from 'vitest'
import { estimateTokens, movement } from '../memory/recall/Results'
import type { ScoredItem } from '../memory/recall/types'
import { rank, score, type Command } from './command'
import { wordDiff } from './diff'
import { compact, extent, linePath, linear, nearestIndex, niceTicks } from './scale'

describe('chart scales', () => {
  it('maps a domain to a range, and a flat domain to the middle', () => {
    expect(linear([0, 10], [100, 0])(5)).toBe(50)
    expect(linear([3, 3], [0, 40])(3)).toBe(20)
  })
  it('finds the extent of finite values only', () => {
    expect(extent([3, null, -1, Number.NaN, 7, undefined])).toEqual([-1, 7])
    expect(extent([null, undefined])).toBeUndefined()
  })
  it('makes round ticks that cover the data, even for one value', () => {
    expect(niceTicks(0, 1033, 4)).toEqual({ ticks: [0, 500, 1000, 1500], domain: [0, 1500] })
    expect(niceTicks(0.31, 0.92, 4).ticks).toEqual([0.2, 0.4, 0.6, 0.8, 1])
    const flat = niceTicks(5, 5)
    expect(flat.domain[0]).toBeLessThan(5)
    expect(flat.domain[1]).toBeGreaterThan(5)
  })
  it('breaks a line at a missing point', () => {
    expect(linePath([[0, 0], [1, 1], null, [3, 3]])).toBe('M0.0,0.0L1.0,1.0M3.0,3.0')
  })
  it('writes numbers short past ten thousand and picks the nearest point', () => {
    expect([compact(1284), compact(11_821), compact(240_000), compact(3_400_000)]).toEqual(['1,284', '11.8k', '240k', '3.4M'])
    expect(nearestIndex(55, 10, 110, 11)).toBe(5)
    expect(nearestIndex(-40, 10, 110, 11)).toBe(0)
  })
})

describe('Ctrl K', () => {
  const command = (title: string, group: Command['group'] = 'Pages', keywords?: string): Command => ({ id: title, group, title, keywords, run: () => {} })
  it('scores a title start above a word start above anywhere above keywords only', () => {
    const q = 'rev'
    expect(score({ title: 'Review' }, q)).toBeGreaterThan(score({ title: 'Open the review queue' }, q))
    expect(score({ title: 'Open the review queue' }, q)).toBeGreaterThan(score({ title: 'Prerevised notes' }, q))
    expect(score({ title: 'Prerevised notes' }, q)).toBeGreaterThan(score({ title: 'Candidates', keywords: 'review' }, q))
    expect(score({ title: 'Graph' }, 'rev')).toBe(-1)
    // Every word must appear.
    expect(score({ title: 'Ask memory', keywords: 'recall search' }, 'ask search')).toBeGreaterThan(0)
    expect(score({ title: 'Ask memory' }, 'ask graph')).toBe(-1)
  })
  it('puts the group with the closest match first, then memories, the graph, pages and actions, a few of each', () => {
    const commands = [
      command('Health'), command('Remember a fact', 'Do', 'health'), command('Health checks pass', 'Memories'),
      command('health-service', 'In the graph'), ...Array.from({ length: 9 }, (_, i) => command(`Health note ${i}`, 'Memories')),
    ]
    // A page's own name wins, so typing it and pressing Enter opens it.
    const ranked = rank(commands, 'health', 3)
    expect(ranked.map(c => c.group)).toEqual(['Pages', 'Memories', 'Memories', 'Memories', 'In the graph', 'Do'])
    expect(ranked[0].title).toBe('Health')
    // Among titles that start with the query, the shorter, closer match is first.
    expect(ranked[1].title).toBe('Health note 0')
    // What the service found by meaning stays, even without the words.
    expect(rank([{ ...command('Billing retries', 'Memories'), found: true }], 'payment').map(c => c.title)).toEqual(['Billing retries'])
    // Otherwise memories lead.
    expect(rank(commands, 'note 3').map(c => c.group)).toEqual(['Memories'])
    expect(rank([command('Graph'), command('Graph links in billing', 'Memories')], 'links').map(c => c.group)).toEqual(['Memories'])
  })
})

describe('the change a proposal makes', () => {
  it('marks words added and removed, keeping the rest', () => {
    expect(wordDiff('Run the billing tests with npm', 'Run the billing tests with cargo test')).toEqual([
      { kind: 'same', text: 'Run the billing tests with ' },
      { kind: 'removed', text: 'npm' },
      { kind: 'added', text: 'cargo test' },
    ])
    expect(wordDiff('same words', 'same words')).toEqual([{ kind: 'same', text: 'same words' }])
  })
  it('gives up on word detail for very long texts rather than freezing the page', () => {
    const long = 'word '.repeat(700)
    expect(wordDiff(long, `${long}more`, 600)).toEqual([{ kind: 'removed', text: long }, { kind: 'added', text: `${long}more` }])
  })
})

describe('Ask memory results', () => {
  const item = (id: string, retrieval_score?: number) => ({ id, title: id, content: 'x'.repeat(40), retrieval_score }) as ScoredItem
  it('shows how far ranking moved each memory against the search order', () => {
    // Search ordered b, a, c; ranking sent a, b, c.
    expect(movement([item('a', 0.7), item('b', 0.9), item('c', 0.2)])).toEqual([1, -1, 0])
    // Without a search score for every item there is no movement to show.
    expect(movement([item('a', 0.7), item('b')])).toEqual([undefined, undefined])
  })
  it('estimates tokens at about four characters each', () => {
    expect(estimateTokens({ title: 'abcd', content: 'x'.repeat(36) } as ScoredItem)).toBe(10)
    expect(estimateTokens({ title: 'ab', summary: 'cdef' } as ScoredItem)).toBe(2)
  })
})

import { afterEach, describe, expect, it, vi } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryClient } from '../client'
import type { Capabilities } from '../types'
import { Diagnostics, Metadata, OutcomeHealth } from './Evidence'
import {
  bounded,
  canConfigure,
  eligible,
  fresh,
  guidance,
  health,
  percentage,
  pulseState,
  scoreboard,
} from './model'
import { validLive } from '../quality/validation'
import { ScoreboardEvidence } from '../quality/Quality'
import type { Health, Scoreboard } from './types'
import { reasonWords } from '../overview/Overview'
import seed from '../test-data/memory-health-data.json'
const h = seed.health as Health,
  s = seed.scoreboard as unknown as Scoreboard
const caps = {
  scope: { read_only: false },
  operations: ['PUT /api/v1/memory/health/config'],
  expires_at: Date.now() / 1000 + 60,
  fence: { mode: 'learn' },
} as Capabilities
const props = {
  caps,
  client: new MemoryClient('a'),
  openItem: () => {},
  navigate: () => {},
}
afterEach(() => vi.unstubAllGlobals())
describe('a paid provider that refuses calls', () => {
  const since = '2026-12-27T17:37:00Z'
  const limit = { provider: 'OpenRouter', since, what: 'OpenRouter refuses every call to find memories by meaning', why: 'your usage or rate limit there is reached', then: 'Lookups only match words. Raise the limit at OpenRouter.' }
  const key = { ...limit, what: 'OpenRouter refuses every call to put the best match first', why: 'it does not accept your key', then: 'Connect a working OpenRouter key under Models.' }
  const words = (...refusing: (typeof limit)[]) =>
    reasonWords('memory_provider_refused', {
      state: 'degraded', checked_at: null, reasons: [],
      components: { providers: { status: 'degraded', refusing, note: 'Saving still works.' } },
    })
  it('shows every cause of the service with its own remedy', () => {
    const both = words(limit, key)
    expect(both.title).toBe('OpenRouter refuses search calls')
    const began = `This began ${new Date(since).toLocaleString()}`
    expect(both.words).toBe(`${limit.what}. ${began}: ${limit.why}. ${limit.then} ${key.what}. ${began}: ${key.why}. ${key.then} Saving still works.`)
    expect(both.action).toBe('Open Models')
    expect(words(limit, { ...key, provider: 'Voyage' }).title).toBe('OpenRouter and Voyage refuse search calls')
  })
  it('still has words when the service names no provider', () => {
    expect(reasonWords('memory_provider_refused').title).toBe('A paid provider refuses search calls')
  })
})
describe('health evidence semantics', () => {
  it('separates stale, absent and disabled snapshots from active alarms', () => {
    expect(pulseState({ ...h, state: 'healthy', checked_at: null })).toContain('Unknown')
    expect(
      pulseState({
        ...h,
        state: 'healthy',
        checked_at: new Date(0).toISOString(),
      }),
    ).toContain('Stale')
    expect(pulseState({ ...h, enabled: false })).toBe('Monitoring disabled')
    expect(
      pulseState({
        ...h,
        state: 'healthy',
        checked_at: new Date().toISOString(),
      }),
    ).toBe('No active pipeline alarm')
    expect(fresh('invalid')).toBe(false)
    expect(fresh(new Date(Date.now() + 120000).toISOString())).toBe(false)
  })
  it('requires all population exclusions and keeps unknown denominators unknown', () => {
    expect(eligible(s.population)).toBe(true)
    for (const exclusion of ['probe', 'internal', 'setup', 'replay'])
      expect(
        eligible({
          ...s.population!,
          excluded: s.population!.excluded.filter((v) => v !== exclusion),
        }),
      ).toBe(false)
    expect(eligible({ ...s.population!, retired_labels_excluded: false })).toBe(false)
    expect(percentage(1, 0)).toBe('No scored data')
    expect(percentage(null, 100)).toBe('No scored data')
    expect(percentage(0.5, 4)).toContain('low sample')
  })
  it('keeps confirmed output, explicit ratings and task outcomes distinct', () => {
    const automatic_briefing = {
      selected: 12, shown: 3, omitted: 9, unknown_items: 0, sections: { theme: { selected: 12, shown: 3, unknown: 0 } },
      receipts: 2, confirmed: 2, unknown_receipts: 0, confirmed_empty: 1, confirmation_coverage: 1,
      helpful: 1, mixed: 0, unhelpful: 0, unrated: 2, rating_coverage: 1 / 3,
      briefings: 1, passed: 0, failed: 0, unknown_outcomes: 1, outcome_coverage: 0,
      checker_enabled: false, judged: 0, retrieval_sample: 'no_cases', missing_grade_telemetry: false,
    }
    const html = renderToStaticMarkup(<ScoreboardEvidence data={{ ...s, automatic_briefing }} {...props} />)
    expect(html).toContain('Theme rules · 3 of 12 shown · 9 omitted · 0 unknown')
    expect(html).toContain('1 helpful · 0 mixed · 0 unhelpful · 2 unrated')
    expect(html).toContain('0 passed · 0 failed · 1 unknown')
    expect(html).toContain('Automatic usefulness checks are off')
    expect(html).toContain('Too few graded cases')
    expect(html).not.toContain('Expected grading records are missing')
  })
  it('shows pipeline failure even without a qualified quality population', () => {
    const html = renderToStaticMarkup(
      <ScoreboardEvidence data={{ ...s, population: undefined }} {...props} />,
    )
    expect(html).toContain('eligibility unverified')
    expect(html).toContain('embedding deferred')
    expect(html).not.toContain('50.0%')
    expect(html).not.toContain('RAW_DIAGNOSTIC_SENTINEL')
  })
  it('does not turn healthy zero-sample components into positive quality', () => {
    expect(
      renderToStaticMarkup(
        <OutcomeHealth components={s.outcome_health?.components as unknown as Record<string, unknown>} />,
      ),
    ).toContain('Insufficient data')
  })
  it('requires explicit diagnostics disclosure even with consent', () => {
    for (const consent of [false, true])
      expect(renderToStaticMarkup(<Diagnostics value={h} consent={consent} />)).not.toContain(
        'RAW_DIAGNOSTIC_SENTINEL',
      )
    expect(renderToStaticMarkup(<Metadata value={h.components.usefulness_judge} />)).not.toContain(
      'RAW_DIAGNOSTIC_SENTINEL',
    )
  })
  it('guards alarm writes with revision, authorization, negotiation and expiry', () => {
    expect(canConfigure(caps, h)).toBe(true)
    expect(canConfigure(caps, { ...h, configuration: undefined })).toBe(false)
    expect(canConfigure(caps, { ...h, revision: undefined })).toBe(false)
    expect(canConfigure(caps, { ...h, allowed_actions: [] })).toBe(false)
    expect(canConfigure({ ...caps, expires_at: 1 }, h)).toBe(false)
    expect(canConfigure({ ...caps, scope: { ...caps.scope, read_only: true } }, h)).toBe(false)
  })
  it('rejects incompatible and excessive replies instead of crashing or truncating', async () => {
    expect(bounded(Array(401).fill(0))).toBe(false)
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => new Response(JSON.stringify({ status: 'ok' }))),
    )
    await expect(health(props.client, new AbortController().signal)).rejects.toMatchObject({
      code: 'upstream_invalid_response',
    })
    await expect(scoreboard(props.client, 7, new AbortController().signal)).rejects.toMatchObject({
      code: 'upstream_invalid_response',
    })
  })
  it('rejects live-quality shape drift without manufacturing zero samples', () => {
    expect(validLive(s.live_quality)).toBe(true)
    expect(validLive({ ...s.live_quality, rolling: [{ window_days: 7, totals: {} }] })).toBe(false)
    expect(validLive({ ...s.live_quality, causal_ab: null })).toBe(false)
  })
  it('supplies safe remedies for failures and policy-blocked work', () => {
    expect(guidance('judge_bad_json')).toContain('not positive quality samples')
    expect(guidance('quota_exhausted')).toContain('usage limit')
    expect(guidance('policy_paused')).toContain('does not replay')
    expect(guidance('unsupported_client')).toContain('Upgrade')
  })
})

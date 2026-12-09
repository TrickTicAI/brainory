import { afterEach, describe, expect, it, vi } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryClient } from '../client'
import { Overview } from '../overview/Overview'
import { SCORECARD_REPORT, type Capabilities, type ScorecardReport } from '../types'
import { Quality } from './Quality'
import { DailyLine, ScorecardView, change } from './Scorecard'

const m = (value: number | null, reason: string | null = null) => ({ value, reason })
const set = (overall: number | null, used: number | null, helping: number | null, cared: number | null, why = '') => ({
  overall: m(overall, overall === null ? why : null),
  used: m(used, used === null ? why : null),
  helping: m(helping, helping === null ? why : null),
  looked_after: m(cared, cared === null ? why : null),
})
const NO_PRIOR = 'A comparable score on the exact earlier day is missing.'
const body = (day: string, partial: boolean) => ({
  scores: set(6.4, 7, 5.5, 8),
  trends: { '1': set(0.3, 0, -0.2, 2), '7': set(-1, 0.5, -2, 0), '30': set(1.25, 1, 1, 2) },
  weekly: { saves: m(12), rejections: m(0), cleanup: m(3) },
  reasons: ['Memory is not reaching or being deliberately used in enough sessions.'],
  latest_benchmark: m(null, 'The daily score does not include benchmark results yet.'),
  day,
  partial,
})
const full = {
  contract_version: SCORECARD_REPORT,
  definitions_version: 'memory.scorecard/v2',
  target: 9,
  scale: 10,
  generated_at: '2026-10-10T12:00:00Z',
  day: '2026-10-10',
  partial: true,
  summary: body('2026-10-10', true),
  projects: [
    {
      ...body('2026-10-10', true),
      binding_id: 'b1',
      scope_type: 'project',
      project: 'example-project',
      daily_summary: body('2026-10-09', false),
    },
  ],
}
const thin = {
  ...full,
  summary: {
    ...full.summary,
    scores: {
      ...set(null, 0, null, 4, 'Not every included project has enough evidence.'),
      helping: m(null, 'Fewer than 100 usable quality judgments were recorded in the last seven days.'),
    },
    trends: { '1': set(null, null, null, null, NO_PRIOR), '7': set(null, null, null, null, NO_PRIOR), '30': set(null, null, null, null, NO_PRIOR) },
    weekly: {
      saves: m(null, 'A full seven days of activity is not available for every project.'),
      rejections: m(null, 'A full seven days of activity is not available for every project.'),
      cleanup: m(null, 'A full seven days of activity is not available for every project.'),
    },
  },
  projects: [
    { binding_id: 'b2', scope_type: 'global_user', project: '', value: null, reason: 'No daily summary has been stored.' },
  ],
}
const caps = (...paths: string[]) =>
  ({
    scope: { scope_type: 'project' },
    operations: paths.map((p) => `GET /api/v1/memory${p}`),
    expires_at: Date.now() / 1000 + 60,
  }) as Capabilities
const client = new MemoryClient('a')
const props = { client, openItem: () => {}, navigate: () => {} }
const read = async (reply: unknown, daily = false): Promise<ScorecardReport> => {
  const fetcher = vi.fn().mockResolvedValue(new Response(JSON.stringify(reply)))
  vi.stubGlobal('fetch', fetcher)
  const report = await client.scorecard(daily, new AbortController().signal)
  expect(fetcher.mock.calls[0][0]).toBe(`api/memory/v1/scorecard/${daily ? 'daily-summary' : 'report'}`)
  return report
}
afterEach(() => vi.unstubAllGlobals())

describe('memory scorecard', () => {
  it('shows automatic shutoff independently of judge coverage and clears the alert', async () => {
    const reply = (near_empty: boolean, rate: number | null) => ({ ...full, projects: [{ ...full.projects[0],
      automatic_health: { sample_state: 'low_sample', composed_failed: 2, composed_unfinished: 3, composed_unknown: 4, output_acknowledged: 5, selected_without_ack: 6, legacy_unknown_events: 7, fallback:true, boundary_events:10, boundary_injection_rate:.2, skipped: 31, lookups: 20, nonempty: near_empty ? 1 : 2, injection_rate: rate, empty_share: rate === null ? null : 1-rate, near_empty },
    }] })
    const html = renderToStaticMarkup(<ScorecardView report={await read(reply(true, .05))} />)
    expect(html).toContain('role="alert"')
    expect(html).toContain('nearly silent')
    expect(html).toContain('Receipt selection rate')
    expect(html).toContain('Composed failures')
    expect(html).toContain('Selected without output acknowledgement')
    expect(html).toContain('low_sample')
    expect(html).toContain('Legacy events without composition evidence')
    expect(html).toContain('Skipped hook lookups')
    expect(html).toContain('session/task-start fallback')
    expect(html).toContain('use deliberate recall')
    expect(html).toContain('Legacy boundary selection rate')
    expect(html).toContain('20.0%')
    expect(html).toContain('31')
    expect(html).toContain('5.0%')
    expect(html).toContain('95.0%')
    const clear = renderToStaticMarkup(<ScorecardView report={await read(reply(false, .1))} />)
    expect(clear).not.toContain('nearly silent')
    expect(clear).toContain('10.0%')
    const missing = await read(reply(false, null))
    expect('automatic_health' in missing.projects[0] && missing.projects[0].automatic_health?.injection_rate).toBeNull()
  })
  it('shows empty lookups and labels a day stored with earlier definitions', async () => {
    const report = await read({...full, projects: [{...full.projects[0], automatic_injection: {
      lookups: 10, empty_share: 0.6, average_items: 0.4, average_bytes: 120, byte_coverage: 1,
      global_share: 0.25, precision: 0.07, assessment_coverage: 0.34, precision_floor: 0.8,
    }}]})
    const html = renderToStaticMarkup(<ScorecardView report={report} />)
    expect(html).toContain('Automatic memory')
    expect(html).toContain('60.0%')
    expect(html).toContain('Returning nothing is normal')
    // A v4 precision against every injected item is never shown under v5 words.
    expect(html).not.toContain('7.0%')
    expect(html).toContain('Stored with earlier scorecard definitions')
  })
  it('shows the pooled account score, per-project not enough yet, coverage and what helped', async () => {
    const v5 = { definitions_version: 'memory.scorecard/v5' }
    const helping = (judged: number, helped: number, cant_tell: number, enough: boolean) =>
      ({ window_days: 7, judged, cant_tell, helped, minimum: 43, max_margin: 0.15, enough })
    const raw = {
      ...full,
      summary: {
        ...full.summary, ...v5, aggregation: 'pooled_counts',
        scores: { ...full.summary.scores, helping: m(8.4) },
        projects_helping: { with_score: 0, not_enough_yet: 1 },
        helping_evidence: helping(144, 0.84, 1107, true),
        injection_quality: { window_days: 7, injected: 837, decided: 27, cant_tell: 119, unchecked: 691,
          coverage: 27 / 837, assessed_precision: 26 / 27, enough: false, precision_floor: 0.8,
          distinct_items: 3, distinct_sessions: 2, missing_session_items: 1, population_bounds: [0.03, 0.99] },
      },
      projects: [{
        ...full.projects[0], ...v5,
        scores: { ...full.projects[0].scores, overall: m(null, 'x'), helping: m(null, 'Not enough yet: 29 of 43 memories judged.') },
        helping_evidence: helping(29, 0.9, 300, false),
      }],
    }
    const report = await read(raw)
    const html = renderToStaticMarkup(<ScorecardView report={report} />)
    expect(html).toContain('<h3>Account</h3>')
    expect(html).toContain('All projects pooled')
    expect(html).toContain('0 with their own Helping score; 1 not enough yet.')
    expect(html).toContain('8.4 <small>of 10</small>')
    expect(html).toContain('144 recalled memories judged with a clear verdict, and 84% of them helped')
    expect(html).toContain("1107 more were checked, but the grader couldn&#x27;t tell")
    expect(html).toContain('837 shown. Checked with a clear verdict: 27 (3% coverage). Of those, 96% helped (target 80%).')
    expect(html).toContain('119 checked but unclear and 691 not checked; neither counts as a miss.')
    expect(html).toContain('Too few checked to score yet.')
    expect(html).toContain('3 distinct items across 2 known sessions; 1 deliveries lack a session identity.')
    expect(html).toContain('sensitivity bounds are 3%–99%; these are not confidence intervals.')
    expect(html).toContain('Missing outcomes may be selective')
    expect(html).toContain('example-project · overall not available · helping: not enough yet (29 of 43)')
    expect(html).toContain('Not enough yet: a score needs 43, a display threshold, not statistical confidence.')
    expect(html).not.toContain('Stored with earlier scorecard definitions')
    const impossible = await read({ ...raw, summary: { ...raw.summary, injection_quality: { ...raw.summary.injection_quality, coverage: 2 } } })
    expect(impossible.summary).not.toHaveProperty('injection_quality')
  })
  it('shows the full report: score against target, parts, trend, reasons, week and benchmark', async () => {
    const html = renderToStaticMarkup(<ScorecardView report={await read(full)} />)
    expect(html).toContain('6.4 <small>of 10</small>')
    expect(html).toContain('Target 9')
    expect(html).toContain('2.6 below target')
    for (const part of ['Used', 'Helping', 'Looked after', '7.0', '5.5', '8.0']) expect(html).toContain(part)
    expect(html).toContain('Over 30 days')
    expect(html).toContain('<td>up 1.3</td>')
    expect(html).toContain('<td>down 0.2</td>')
    expect(html).toContain('<td>no change</td>')
    expect(html).toContain('not reaching or being deliberately used')
    expect(html).toContain('New memories saved: 12')
    expect(html).toContain('Proposed memories rejected: 0')
    expect(html).toContain('Memories archived or deleted in cleanup: 3')
    expect(html).toContain('Not available. The daily score does not include benchmark results yet.')
    expect(html).toContain('A/B')
    expect(html).toContain('example-project · overall 6.4 of 10')
    expect(html).toContain('Today so far')
  })
  it('shows the service reason for every missing part and never a zero in its place', async () => {
    const html = renderToStaticMarkup(<ScorecardView report={await read(thin)} />)
    expect(html).toContain('Not every included project has enough evidence.')
    expect(html).toContain('Fewer than 100 usable quality judgments')
    expect(html).toContain(NO_PRIOR)
    expect(html).toContain('New memories saved: not available. A full seven days')
    expect(html).toContain('Global memory · not available')
    expect(html).toContain('No daily summary has been stored.')
    expect(html).not.toContain('below target')
    expect(html).not.toContain('no change')
    // Used really is zero here: an observed zero stays a zero, the missing overall does not become one.
    expect(html.match(/0\.0 <small>of 10<\/small>/g)).toHaveLength(1)
    expect(change(m(null, NO_PRIOR))).toBe('not available')
    expect(change(m(0))).toBe('no change')
    const bare = await read({ ...full, summary: { ...full.summary, scores: { overall: { value: null } } } })
    expect(renderToStaticMarkup(<ScorecardView report={bare} />)).toContain('The memory service gave no reason.')
  })
  it('refuses unknown versions and impossible numbers instead of guessing', async () => {
    await expect(read({ ...full, contract_version: 'memory.scorecard-report/v2' })).rejects.toMatchObject({
      code: 'report_unsupported',
    })
    await expect(
      read({ ...full, summary: { ...full.summary, scores: set(11, 7, 5, 8) } }),
    ).rejects.toMatchObject({ code: 'upstream_invalid_response' })
    await expect(read({ ...full, projects: 'none' })).rejects.toMatchObject({ code: 'upstream_invalid_response' })
  })
  it('an older memory service gets a clear not-available state and is never asked for the report', () => {
    const fetcher = vi.fn()
    vi.stubGlobal('fetch', fetcher)
    const html = renderToStaticMarkup(<Quality {...props} caps={caps('/stats', '/health')} />)
    expect(html).toContain('Not available. This memory service version does not offer the readable scorecard')
    expect(html).not.toContain('Quality scoreboard')
    expect(renderToStaticMarkup(<Quality {...props} caps={caps('/scoreboard')} />)).toContain('Quality scoreboard')
    expect(renderToStaticMarkup(<Quality {...props} caps={caps('/scorecard/report')} />)).toContain(
      'Loading the scorecard',
    )
    expect(fetcher).not.toHaveBeenCalled()
  })
})

describe('daily summary on the memory overview', () => {
  const now = Date.parse('2026-10-10T08:00:00Z')
  const daily = { ...full, day: '2026-10-09', partial: false, summary: body('2026-10-09', false) }
  it('shows the stored score and its change from the day before', async () => {
    const html = renderToStaticMarkup(<DailyLine report={await read(daily, true)} now={now} />)
    expect(html).toContain('Yesterday: <strong>6.4 of 10</strong> (target 9).')
    expect(html).toContain('Change from the day before: up 0.3.')
  })
  it('names an older day by its date and explains a missing comparison', async () => {
    const old = {
      ...daily,
      day: '2026-10-07',
      summary: { ...daily.summary, trends: { ...daily.summary.trends, '1': set(null, null, null, null, NO_PRIOR) } },
    }
    const html = renderToStaticMarkup(<DailyLine report={await read(old, true)} now={now} />)
    expect(html).toContain('On 2026-10-07 (latest stored day)')
    expect(html).not.toContain('Yesterday')
    expect(html).toContain(`Change from the day before: not available. ${NO_PRIOR}`)
    const none = { ...daily, day: null, summary: { value: null, reason: 'The included projects do not yet have summaries for the same day.' } }
    expect(renderToStaticMarkup(<DailyLine report={await read(none, true)} now={now} />)).toContain(
      'not available. The included projects do not yet have summaries for the same day.',
    )
  })
  it('sits on Home, and says so when the service does not offer it', () => {
    const view = (c: Capabilities) =>
      renderToStaticMarkup(<Overview client={client} caps={c} navigate={() => {}} invalidate={() => {}} />)
    expect(view(caps('/scorecard/daily-summary'))).toContain('Checking the memory score')
    expect(view(caps('/stats'))).toContain('This memory service version does not report a score yet.')
  })
})

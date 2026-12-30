import { GradeLifecycle } from './GradeLifecycle'
import { supports } from '../client'
import { LookupReliabilityPanel } from './LookupReliability'
import { Meter, Ring } from '../../ui/charts'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
import { stamp } from '../health/model'
import {
  scoreKeys,
  trendDays,
  type Capabilities,
  type Measurement,
  type ScoreKey,
  type ScorecardReport,
  type ScorecardSection,
} from '../types'

export const offersScorecard = (caps: Capabilities | undefined) => supports(caps, 'GET', '/scorecard/report')
export const offersDailySummary = (caps: Capabilities | undefined) =>
  supports(caps, 'GET', '/scorecard/daily-summary')

const names: Record<ScoreKey, [string, string]> = {
  overall: ['Overall', 'All three together'],
  used: ['Used', 'Relevant automatic memory and deliberate use'],
  helping: ['Helping', 'Judged usefulness of recalled memory'],
  looked_after: ['Looked after', 'Memory is checked and cleaned up'],
}
const spans = { '1': 'Since the day before', '7': 'Over 7 days', '30': 'Over 30 days' } as const
const one = (n: number) => (Math.round(n * 10) / 10).toFixed(1)
/** A point change in words. A missing change is never shown as "no change". */
export function change(m: Measurement) {
  if (m.value === null) return 'not available'
  const rounded = Math.round(m.value * 10) / 10
  return rounded === 0 ? 'no change' : `${rounded > 0 ? 'up' : 'down'} ${one(Math.abs(rounded))}`
}
const missing = (m: Measurement) => m.reason ?? 'The memory service gave no reason.'

function Score({ m, scale }: { m: Measurement; scale: number }) {
  return m.value === null ? (
    <>
      <strong>Not available</strong>
      <span className="memory-score-why">{missing(m)}</span>
    </>
  ) : (
    <strong>
      {one(m.value)} <small>of {scale}</small>
    </strong>
  )
}
function Count({ label, m }: { label: string; m: Measurement }) {
  return (
    <li>
      {label}: {m.value === null ? `not available. ${missing(m)}` : Math.round(m.value)}
    </li>
  )
}

/** How a score moved over 1, 7 and 30 days, as small bars either side of zero. */
function Moves({ section: s, scale }: { section: ScorecardSection; scale: number }) {
  const span = Math.max(0.5, ...trendDays.flatMap((d) => scoreKeys.map((k) => Math.abs(s.trends[d][k].value ?? 0))))
  return (
    <div className="ui-moves" aria-hidden="true">
      {scoreKeys.map((key) => (
        <div key={key} className="ui-moves-row">
          <span>{names[key][0]}</span>
          {trendDays.map((d) => {
            const v = s.trends[d][key].value
            return (
              <span key={d} className="ui-moves-cell" title={`${names[key][0]} · ${spans[d]}: ${change(s.trends[d][key])}`}>
                {v == null ? <i className="ui-moves-none" /> : <i className={v >= 0 ? 'up' : 'down'} style={{ width: `${(Math.abs(v) / span) * 50}%` }} />}
              </span>
            )
          })}
        </div>
      ))}
      <div className="ui-moves-row ui-faint"><span />{trendDays.map((d) => <span key={d} className="ui-moves-cell ui-small">{spans[d]}</span>)}</div>
      <span hidden>{scale}</span>
    </div>
  )
}

const pct = (n: number) => `${Math.round(n * 100)}%`
/** Scorecard v5 in words: what was judged, what was checked, and how much of it helped. */
export function Evidence({ section: s, heading: H }: { section: ScorecardSection; heading: 'h3' | 'h4' }) {
  const h = s.helping_evidence,
    q = s.injection_quality
  if (!h && !q)
    return s.definitions_version ? null : (
      <p className="ui-muted ui-small">
        Stored with earlier scorecard definitions. The checked share and how much of it helped start with scorecard v5.
      </p>
    )
  return (
    <div className="ui-score-block memory-score-evidence">
      <p className="ui-muted ui-small">These are descriptive judgments of checked items. Missing outcomes may be selective; repeated items and sessions are correlated. No population confidence interval or proof of benefit is available from these counts.</p>
      <H>Is it helping</H>
      {q && (q.unknown_receipts == null ? <p>Final output is unknown for legacy delivery counts.</p> :
        q.unknown_receipts > 0 && <p>Delivery is unknown for {q.unknown_receipts} automatic lookup results.</p>)}
      {h && (
        <p>
          Last {h.window_days} days: {h.judged} recalled {h.judged === 1 ? 'memory' : 'memories'} judged with a clear
          verdict{h.helped !== null && `, and ${pct(h.helped)} of them helped (mixed counts half)`}. {h.cant_tell} more
          were checked, but the grader couldn't tell; those count neither way.
          {!h.enough &&
            ` Not enough yet: a score needs ${h.minimum}, a display threshold, not statistical confidence.`}
        </p>
      )}
      {q &&
        (q.injected === 0 ? (
          <p>No automatic item output was confirmed in the last {q.window_days} days.</p>
        ) : (
          <p>
            Automatic memory, last {q.window_days} days: {q.injected} shown. Checked with a clear verdict: {q.decided} (
            {pct(q.coverage ?? 0)} coverage).
            {q.assessed_precision !== null &&
              ` Of those, ${pct(q.assessed_precision)} helped (target ${pct(q.precision_floor)}).`}{' '}
            {q.cant_tell} checked but unclear and {q.unchecked} not checked; neither counts as a miss.
            {!q.enough && ' Too few checked to score yet.'}
            {q.distinct_items != null && ` ${q.distinct_items} distinct items across ${q.distinct_sessions ?? 'unknown'} known sessions; ${q.missing_session_items ?? 'unknown'} deliveries lack a session identity.`}
            {q.population_bounds && ` Across all deliveries, the missing-label sensitivity bounds are ${pct(q.population_bounds[0])}–${pct(q.population_bounds[1])}; these are not confidence intervals.`}
          </p>
        ))}
    </div>
  )
}

export function ScorecardBody({
  section: s,
  target,
  scale,
  heading: H = 'h3',
}: {
  section: ScorecardSection
  target: number
  scale: number
  heading?: 'h3' | 'h4'
}) {
  const overall = s.scores.overall
  const gaps = [
    ...new Set(trendDays.flatMap((d) => scoreKeys.map((k) => s.trends[d][k])).flatMap((m) => m.reason ?? [])),
  ]
  const series: Record<ScoreKey, number> = { overall: 1, used: 1, helping: 7, looked_after: 3 }
  return (
    <div className="ui-scorecard">
      <div className="ui-grid ui-score-top">
        <div className="ui-score-hero">
          <Ring value={overall.value} max={scale} target={target} size={176} />
          <p className="memory-score-headline">
            <span className="ui-eyebrow">Overall</span>
            {overall.value === null ? <Score m={overall} scale={scale} /> : <span className="sr-only"><Score m={overall} scale={scale} /></span>}
            <span>
              Target {target}.{' '}
              {overall.value !== null &&
                (overall.value >= target ? 'At or above target.' : `${one(target - overall.value)} below target.`)}
            </span>
          </p>
        </div>
        <ul className="memory-score-grid ui-score-parts-list">
          {scoreKeys.slice(1).map((key) => (
            <li key={key}>
              <span>{names[key][0]}</span>
              <Score m={s.scores[key]} scale={scale} />
              {s.scores[key].value !== null && <Meter value={s.scores[key].value! / scale} color={`var(--series-${series[key]})`} label={`${names[key][0]} ${s.scores[key].value}`} />}
              <span className="memory-score-why">{names[key][1]}</span>
            </li>
          ))}
        </ul>
      </div>
      {s.lookup_reliability && <LookupReliabilityPanel value={s.lookup_reliability} />}
      {s.automatic_health && <div className="ui-score-block">
        <H>Automatic delivery · last 24 hours</H>
        {s.automatic_health.fallback && <p><strong>Automatic memory uses the session/task-start fallback.</strong> It searches when the first task is known and when the task or card changes. Other prompts are skipped; use deliberate recall during the task. The precision gate still abstains when evidence is insufficient. Delivery rates below describe eligible starts, not every prompt. This is a fallback, not a claim that per-prompt recall has recovered.</p>}
        {(s.automatic_health.boundary_state_failures ?? 0) > 0 && <p role="alert">Some hooks could not identify or retain the current task. Their automatic recall was skipped; check the client rollout before accepting this day.</p>}
        {s.automatic_health.near_empty && <p role="alert">Automatic memory is nearly silent despite hook traffic. Fewer than 10% of at least 20 lookups returned memory.</p>}
        <dl>
          <div><dt>Receipt sample</dt><dd>{s.automatic_health.sample_state ?? 'Unknown (legacy reader)'}</dd></div>
          <div><dt>Legacy attributed receipts</dt><dd>{s.automatic_health.legacy_lookups ?? 'Not available'}</dd></div>
          <div><dt>Legacy events without composition evidence</dt><dd>{s.automatic_health.legacy_unknown_events ?? 'Not available'}</dd></div>
          <div><dt>Composed failures</dt><dd>{s.automatic_health.composed_failed ?? 'Not available'}</dd></div>
          <div><dt>Unfinished compositions</dt><dd>{s.automatic_health.composed_unfinished ?? 'Not available'}</dd></div>
          <div><dt>Unknown attribution</dt><dd>{s.automatic_health.composed_unknown ?? 'Not available'}</dd></div>
          <div><dt>Client output acknowledged</dt><dd>{s.automatic_health.output_acknowledged ?? 'Not available'}</dd></div>
          <div><dt>Selected without output acknowledgement</dt><dd>{s.automatic_health.selected_without_ack ?? 'Not available'}</dd></div>
          <div><dt>Eligible hook lookups</dt><dd>{s.automatic_health.lookups === null ? 'Not available' : s.automatic_health.lookups}</dd></div>
          <div><dt>Task boundaries</dt><dd>{s.automatic_health.boundary_events ?? 'Not available'}</dd></div>
          <div><dt>Task identity/state errors (lookups)</dt><dd>{s.automatic_health.boundary_state_failures ?? 'Not available'}</dd></div>
          <div><dt>Selections outside task boundaries (lookups)</dt><dd>{s.automatic_health.out_of_boundary_injections ?? 'Not available'}</dd></div>
          <div><dt>Legacy boundary selection rate</dt><dd>{s.automatic_health.boundary_injection_rate == null ? 'Not available' : `${one(s.automatic_health.boundary_injection_rate * 100)}%`}</dd></div>
          <div><dt>Task prompts</dt><dd>{s.automatic_health.task_prompts ?? 'Not available'}</dd></div>
          <div><dt>Legacy task prompt selection rate</dt><dd>{s.automatic_health.task_injection_rate == null ? 'Not available' : `${one(s.automatic_health.task_injection_rate * 100)}%`}</dd></div>
          <div><dt>Unclassified lookups</dt><dd>{s.automatic_health.unclassified_receipts ?? 'Not available'}</dd></div>
          <div><dt>Skipped hook lookups</dt><dd>{s.automatic_health.skipped ?? 'Not available'}</dd></div>
          <div><dt>Receipt selection rate</dt><dd>{s.automatic_health.injection_rate === null ? 'Not available' : `${one(s.automatic_health.injection_rate * 100)}%`}</dd></div>
          <div><dt>Empty lookup rate</dt><dd>{s.automatic_health.empty_share === null ? 'Not available' : `${one(s.automatic_health.empty_share * 100)}%`}</dd></div>
        </dl>
      </div>}
      {s.automatic_injection && <div className="ui-score-block">
        <H>Automatic memory</H>
        <p>Returning nothing is normal when no memory helps the prompt.</p>
        <dl>
          {([
            ['lookups', 'Lookups', false], ['confirmed', 'Confirmed output', false], ['unknown', 'Unknown output', false],
            ['injection_rate', 'Nonempty share of confirmed results', true], ['empty_share', 'Empty share of confirmed results', true],
            ['average_items', 'Average shown per confirmed result', false], ['average_bytes', 'Average bytes before formatting', false], ['byte_coverage', 'Measured bytes share', true],
            ['global_share', 'Global share', true],
          ] as const).map(([key, label, percent]) => {
            const value = s.automatic_injection![key]
            return <div key={key}><dt>{label}</dt><dd>{value == null ? 'Not available' : percent ? `${one(value * 100)}%` : one(value)}</dd></div>
          })}
        </dl>
      </div>}
      <Evidence section={s} heading={H} />
      <div className="ui-grid ui-cols-2 ui-score-more">
      <div className="ui-score-block">
      <H>Trend</H>
      <Moves section={s} scale={scale} />
      <details className="ui-more">
        <summary>Trend as a table</summary>
        <table className="memory-score-trend st-table">
          <thead>
            <tr>
              <th scope="col">Score</th>
              {trendDays.map((d) => (
                <th scope="col" key={d}>
                  {spans[d]}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {scoreKeys.map((key) => (
              <tr key={key}>
                <th scope="row">{names[key][0]}</th>
                {trendDays.map((d) => (
                  <td key={d}>{change(s.trends[d][key])}</td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </details>
      {gaps.map((reason) => (
        <p className="memory-score-why" key={reason}>
          Where a change is not available: {reason}
        </p>
      ))}
      </div>
      <div className="ui-score-block">
      <H>What is pulling the score down</H>
      {s.reasons.length ? (
        <ul className="ui-reasons">
          {s.reasons.map((reason) => (
            <li key={reason}>{reason}</li>
          ))}
        </ul>
      ) : (
        <p className="ui-muted">The memory service reported nothing pulling the score down.</p>
      )}
      </div>
      <div className="ui-score-block">
      <H>This week</H>
      <ul className="ui-week">
        <Count label="New memories saved" m={s.weekly.saves} />
        <Count label="Proposed memories rejected" m={s.weekly.rejections} />
        <Count label="Memories archived or deleted in cleanup" m={s.weekly.cleanup} />
      </ul>
      </div>
      <div className="ui-score-block">
      <H>Latest benchmark</H>
      <p className="ui-muted">
        {s.latest_benchmark.value === null
          ? `Not available. ${missing(s.latest_benchmark)}`
          : one(s.latest_benchmark.value)}
      </p>
      <H>With and without memory (A/B)</H>
      <p className="ui-muted ui-small">
        This scorecard format does not carry an A/B result. Whether a comparison exists is counted inside the
        Helping score and listed above when it is missing.
      </p>
      </div>
      </div>
    </div>
  )
}

export function ScorecardView({ report: r }: { report: ScorecardReport }) {
  return (
    <>
      <p className="ui-muted">
        {r.partial
          ? `Today so far${r.day ? ` (${r.day}, UTC)` : ''}. The score can still move as today's evidence arrives.`
          : `Stored summary${r.day ? ` for ${r.day} (UTC)` : ''}.`}{' '}
        {r.generated_at && `Checked ${stamp(r.generated_at)}. `}
        {r.projects.length} {r.projects.length === 1 ? 'project' : 'projects'}{' '}
        included.
      </p>
      {'unavailable' in r.summary ? (
        <p role="status" className="ui-strip warn">
          <strong>Account score not available.</strong> {r.summary.unavailable}
        </p>
      ) : (
        <section className="st-card ui-pad" aria-label="Account score">
          <h3>Account</h3>
          <p className="ui-muted ui-small">
            {r.summary.aggregation === 'pooled_counts'
              ? 'All projects pooled: their counts are added together, so the account has a score before any one project does.'
              : 'All included projects.'}
            {r.summary.projects_helping &&
              ` ${r.summary.projects_helping.with_score} with their own Helping score; ${r.summary.projects_helping.not_enough_yet} not enough yet.`}
          </p>
          <ScorecardBody section={r.summary} target={r.target} scale={r.scale} />
        </section>
      )}
      <section className="st-card ui-pad">
        <h3>By project</h3>
        {r.projects.length === 0 && <p className="ui-muted">No project you may inspect is included.</p>}
        <div className="ui-projects">
          {r.projects.map((p) => {
            const value = 'unavailable' in p ? null : p.scores.overall.value
            const week = 'unavailable' in p ? null : p.trends['7'].overall.value
            return (
              <details key={p.binding_id} className="ui-project-row">
                <summary>
                  <span className="ui-project-name">
                    {p.scope_type === 'global_user' ? 'Global memory' : p.project || 'Unnamed project'} ·{' '}
                    {'unavailable' in p
                      ? 'not available'
                      : `${p.scores.overall.value === null ? 'overall not available' : `overall ${one(p.scores.overall.value)} of ${r.scale}`} · ${
                          p.scores.helping.value === null
                            ? p.helping_evidence && !p.helping_evidence.enough
                              ? `helping: not enough yet (${p.helping_evidence.judged} of ${p.helping_evidence.minimum})`
                              : 'helping not available'
                            : `helping ${one(p.scores.helping.value)}`
                        }`}
                  </span>
                  {value !== null && <span className="ui-project-meter"><Meter value={value / r.scale} color={value >= r.target ? 'var(--success)' : 'var(--accent)'} label={`Overall ${value}`} /></span>}
                  {week !== null && week !== undefined && <span className={`ui-small ${week >= 0 ? 'ui-up' : 'ui-down'}`}>{week >= 0 ? '+' : ''}{one(week)} this week</span>}
                </summary>
                {'unavailable' in p ? (
                  <p>{p.unavailable}</p>
                ) : (
                  <><ScorecardBody section={p} target={r.target} scale={r.scale} heading="h4" /><GradeLifecycle days={p.daily_grades} /></>
                )}
              </details>
            )
          })}
        </div>
      </section>
    </>
  )
}

export function Scorecard({ client }: Pick<PanelProps, 'client'>) {
  const data = useResource('scorecard-report', (signal) => client.scorecard(false, signal))
  return (
    <section aria-label="Memory scorecard" className="memory-scorecard ui-page">
      <div className="ui-row-head">
        <h3>Memory scorecard</h3>
        <button type="button" className="st-btn sm" disabled={data.loading} onClick={data.refresh}>
          Refresh score
        </button>
      </div>
      {data.loading && <p role="status" className="ui-muted">Loading the scorecard…</p>}
      {data.error !== undefined && <Failure error={data.error} retry={data.refresh} />}
      {data.data && <ScorecardView report={data.data} />}
    </section>
  )
}

/** The stored daily summary in one line. An older day is named by its date, never called yesterday. */
export function DailyLine({ report: r, now = Date.now() }: { report: ScorecardReport; now?: number }) {
  if ('unavailable' in r.summary)
    return (
      <p>
        Daily memory score: not available. {r.summary.unavailable}
      </p>
    )
  const { overall } = r.summary.scores,
    delta = r.summary.trends['1'].overall
  const yesterday = new Date(now - 86400000).toISOString().slice(0, 10)
  const when = r.day === yesterday ? 'Yesterday' : r.day ? `On ${r.day} (latest stored day)` : 'Latest stored day'
  return (
    <p>
      Daily memory score. {when}:{' '}
      {overall.value === null ? (
        `not available. ${missing(overall)}`
      ) : (
        <>
          <strong>
            {one(overall.value)} of {r.scale}
          </strong>{' '}
          (target {r.target}).
        </>
      )}{' '}
      Change from the day before: {change(delta)}
      {delta.value === null ? `. ${missing(delta)}` : '.'}
    </p>
  )
}
export function DailySummary({ client, caps }: Pick<PanelProps, 'client' | 'caps'>) {
  const offered = offersDailySummary(caps)
  const data = useResource(`scorecard-daily:${offered}`, async (signal) =>
    offered ? client.scorecard(true, signal) : undefined,
  )
  if (!offered) return <p>Daily memory score: this memory service version does not offer it.</p>
  if (data.error !== undefined) return <Failure error={data.error} retry={data.refresh} />
  return data.data ? <DailyLine report={data.data} /> : <p role="status">Checking the daily memory score…</p>
}

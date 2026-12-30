import { useState } from 'react'
import { GraderAudit } from './GraderAudit'
import { CausalAb } from './CausalAb'
import { Segmented } from '../../kit'
import { Donut, Meter, StackedBars } from '../../ui/charts'
import { Ghost, NeedsUpdate } from '../../ui/parts'
import { MemoryError, supports } from '../client'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
import { eligible, fresh, percentage, scoreboard, stamp } from '../health/model'
import { Metadata, OutcomeHealth, Reasons } from '../health/Evidence'
import type { BriefingEvidence, Scoreboard } from '../health/types'
import { LiveQuality } from './LiveQuality'
import { Scorecard, offersScorecard } from './Scorecard'
/** The readable scorecard when the service offers it; otherwise the older scoreboard, or a plain refusal. */
export function Quality(props: PanelProps) {
  return (
    <div className="ui-page">
      <QualityReport {...props} />
      {offersScorecard(props.caps) && (supports(props.caps, 'GET', '/scoreboard') ? <Scoreboard {...props} /> : (
        <NeedsUpdate part="scoreboard">
          <div className="ui-grid ui-cols-3">
            {['Was it helpful?', 'From said to kept', 'Recall test results'].map((t) => (
              <section key={t} className="st-card ui-pad"><h3>{t}</h3><Ghost h={110} w="100%" /><Ghost w="60%" /></section>
            ))}
          </div>
        </NeedsUpdate>
      ))}
      <GraderAudit {...props} />
      <CausalAb {...props} />
    </div>
  )
}
function QualityReport(props: PanelProps) {
  if (offersScorecard(props.caps)) return <Scorecard client={props.client} />
  if (supports(props.caps, 'GET', '/scoreboard')) return <Scoreboard {...props} />
  return (
    <section aria-label="Memory quality">
      <h3>Memory scorecard</h3>
      <p role="status">
        Not available. This memory service version does not offer the readable scorecard, so there is no score
        to show. Nothing is wrong with the connection; the score appears once the memory service is updated.
      </p>
    </section>
  )
}
function Scoreboard(props: PanelProps) {
  const [days, setDays] = useState(30)
  const data = useResource(`scoreboard:${days}`, (signal) => {
    if (!supports(props.caps, 'GET', '/scoreboard')) throw new MemoryError('coverage_incomplete')
    return scoreboard(props.client, days, signal)
  })
  return (
    <section aria-label="Memory quality" className="ui-page">
      <div className="ui-row-head">
        <h3>Quality scoreboard</h3>
        <span className="ui-inline">
          <Segmented label="Scoreboard window" small value={days} onChange={setDays} options={[7, 30, 90].map((d) => ({ value: d, label: `${d} days` }))} />
          <button type="button" className="st-btn sm" disabled={data.loading || data.error !== undefined} onClick={data.refresh}>Refresh quality</button>
        </span>
      </div>
      {data.loading && <p role="status">Loading quality evidence…</p>}
      {data.error !== undefined && <Failure error={data.error} retry={data.refresh} />}
      {data.data && <ScoreboardEvidence data={data.data} {...props} />}
    </section>
  )
}
const coverage = (value: number | null) => value == null ? 'Unknown' : `${Math.round(value * 100)}%`

export function Briefings({ data: b }: { data: BriefingEvidence }) {
  return (
    <section aria-label="Automatic briefings" className="st-card ui-pad">
      <h3>Automatic briefings</h3>
      <p>{b.selected} selected · {b.shown} shown · {b.omitted} omitted · {b.unknown_items} unknown</p>
      <p className="ui-muted ui-small">
        The client confirmed {b.confirmed} of {b.receipts} lookup results ({coverage(b.confirmation_coverage)}).
        {' '}{b.confirmed_empty} were empty. Delivery is unknown for {b.unknown_receipts}.
      </p>
      <div className="ui-grid ui-cols-3">
        <div>
          <h4>Final output</h4>
          {Object.keys(b.sections).length === 0 && <p>No items selected</p>}
          {Object.entries({ standing: 'Standing instructions', theme: 'Theme rules', rulebook: 'Project rules', task: 'Task memories', unknown: 'Unclassified items' }).map(([key, label]) => {
            const row = b.sections[key]
            return row && <p key={key}>{label} · {row.shown} of {row.selected} shown · {row.selected - row.shown - row.unknown} omitted · {row.unknown} unknown</p>
          })}
        </div>
        <div>
          <h4>Explicit ratings</h4>
          <p>{b.helpful} helpful · {b.mixed} mixed · {b.unhelpful} unhelpful · {b.unrated} unrated</p>
          <p>Rating coverage · {coverage(b.rating_coverage)}</p>
        </div>
        <div>
          <h4>Verified task completion</h4>
          <p>{b.passed} passed · {b.failed} failed · {b.unknown_outcomes} unknown</p>
          <p>Outcome coverage · {coverage(b.outcome_coverage)} across {b.briefings} nonempty briefings</p>
        </div>
      </div>
      <p className="ui-muted ui-small">
        Only board or owner reports tied to a single task establish completion. A passing task does not show which memories helped.
        Repeated lookups and matching words carry no rating.
      </p>
      <p>Automatic usefulness checks are {b.checker_enabled ? 'on' : 'off'}. {b.judged} items have a clear automated judgment.</p>
      {['no_cases', 'insufficient_cases'].includes(b.retrieval_sample ?? '') && <p>Too few graded cases to assess retrieval.</p>}
      {b.retrieval_sample == null && <p>Retrieval sample size is unknown.</p>}
      {b.retrieval_sample === 'partial' && <p role="alert">Some retrieval cases could not be evaluated.</p>}
      {b.missing_grade_telemetry && <p role="alert">Expected grading records are missing after completed sessions.</p>}
    </section>
  )
}

export function ScoreboardEvidence({ data: s, ...props }: { data: Scoreboard } & PanelProps) {
  const qualified = eligible(s.population)
  const u = s.usefulness,
    p = s.promotion,
    r = s.retrieval?.latest,
    t = s.task_ready?.latest
  return (
    <>
      <p>
        {fresh(s.window.generated_at) ? 'Fresh snapshot' : 'Stale snapshot'} · generated{' '}
        {stamp(s.window.generated_at)}. Window {stamp(s.window.window_start)} – {stamp(s.window.window_end)} (
        {s.window.window_days} days).
      </p>
      <p>
        A connected provider or completed HTTP request is not measured memory quality. Stored evaluations do
        not certify current readiness.
      </p>
      <section className="st-card ui-pad">
        <h3>Pipeline health</h3>
        <Metadata value={s.pipeline} />
        <button type="button" className="st-btn sm" onClick={() => props.navigate('health')}>Inspect Activity and failed work</button>
      </section>
      <section className="st-card ui-pad">
        <h3>Corpus</h3>
        <Metadata value={s.corpus} />
      </section>
      {!qualified ? (
        <p role="status">
          User-quality eligibility unverified. The adapter must exclude probes, internal sessions, setup,
          replay and retired labels before these aggregates can be shown as user quality.
        </p>
      ) : (
        <>
          <p>
            Measured user population only. Probe, internal, setup and replay traffic and retired labels
            excluded by the authority.
          </p>
          {s.automatic_briefing ? <Briefings data={s.automatic_briefing} /> : <p>Final client output and task completion are unknown on this service version.</p>}
          <div className="ui-grid ui-cols-3">
          <section className="st-card ui-pad">
            <h3>Usefulness</h3>
            <p className="ui-muted ui-small">{s.automatic_briefing ? 'Explicit ratings and automated judgments across confirmed briefings and deliberate recalls.' : 'Legacy estimates may include unconfirmed selections and indirect signals.'}</p>
            {u ? (
              <>
                <div className="ui-donut-row">
                  <Donut headline={u.usefulness_rate == null ? '—' : `${Math.round(u.usefulness_rate * 100)}%`} caption="helpful"
                    parts={[{ name: 'Helpful', value: u.positive, color: 'var(--success)' }, { name: 'Mixed', value: u.mixed, color: 'var(--series-4)' },
                      { name: 'Not helpful', value: u.negative, color: 'var(--danger)' }, { name: 'Not rated', value: u.unknown, color: 'var(--border-strong)' }]} />
                  <ul className="ui-legend ui-legend-col">
                    <li><i style={{ background: 'var(--success)' }} />Helpful {u.positive}</li><li><i style={{ background: 'var(--series-4)' }} />Mixed {u.mixed}</li>
                    <li><i style={{ background: 'var(--danger)' }} />Not helpful {u.negative}</li><li><i style={{ background: 'var(--border-strong)' }} />Not rated {u.unknown}</li>
                  </ul>
                </div>
                <p>
                  {percentage(u.usefulness_rate, u.decided_injections)} · {u.decided_injections} rated /{' '}
                  {u.injections} injections. Coverage {percentage(u.usefulness_coverage, u.injections)}.
                </p>
                <p>
                  Positive {u.positive} · negative {u.negative} · mixed {u.mixed} · unknown {u.unknown}.
                </p>
              </>
            ) : (
              <p>Usefulness not reported</p>
            )}
          </section>
          <section className="st-card ui-pad">
            <h3>Promotion funnel</h3>
            {p ? (
              <>
                <div className="ui-funnel">
                  {[['Proposed', p.candidates], ['Decided', p.promoted + p.merged + p.rejected], ['Kept', p.promoted + p.merged]].map(([name, n], i) => (
                    <div key={name as string}><span className="ui-row-head ui-small"><span>{name}</span><b>{n}</b></span>
                      <Meter value={(n as number) / Math.max(1, p.candidates)} color={`color-mix(in srgb, var(--accent) ${100 - i * 18}%, var(--series-7))`} label={`${name}: ${n}`} /></div>
                  ))}
                </div>
                <p>
                  Proposed {p.candidates} → accepted {p.promoted} + merged {p.merged}; pending {p.pending},
                  deferred {p.deferred}, rejected {p.rejected}.
                </p>
                <p>
                  {percentage(p.promotion_rate, p.promoted + p.merged + p.rejected)} of decided candidates.
                  Acceptance is not evidence of use.
                </p>
              </>
            ) : (
              <p>Promotion not reported</p>
            )}
          </section>
          <section className="st-card ui-pad" aria-label="Recall test">
            <h3>Recall test</h3>
            {r ? <div className="ui-stat-value">{percentage(r.hit_rate, r.evaluated_cases)}</div> : <p className="ui-muted">Not measured</p>}
            {r && <p className="ui-muted ui-small">found the right memory in the top {r.k} · {r.evaluated_cases} cases</p>}
          </section>
          </div>
          <LiveQuality data={s.live_quality} />
          <OutcomeHealth components={s.outcome_health?.components as unknown as Record<string, unknown>} />
          <Reasons reasons={s.outcome_health?.reasons ?? []} {...props} />
          <section aria-label="Task-ready metrics" className="st-card ui-pad">
            <h3>Task-ready metrics</h3>
            {t ? (
              <>
                <p>
                  {t.status === 'no_data' || t.gate_status === 'no_data'
                    ? 'No data — evaluation abstained'
                    : t.regressed
                      ? 'Regressed'
                      : t.gate_status === 'baseline_collecting'
                        ? 'Baseline collecting'
                        : 'Stored task-ready evaluation'}
                </p>
                <p>
                  {t.eligible_count} eligible / {t.observation_count} observations; minimum{' '}
                  {t.minimum_sample_size}.{' '}
                  {t.status !== 'no_data' && t.gate_status !== 'no_data'
                    ? percentage(t.task_ready_rate, t.eligible_count)
                    : 'No scored data'}
                  .
                </p>
                <Metadata value={t} />
                <p>
                  Ineligible observations:{' '}
                  {Object.values(t.ineligible_reasons ?? {}).reduce((a, b) => a + b, 0)}. Baseline{' '}
                  {t.baseline_eval_count} / {t.baseline_days_required} days.
                </p>
              </>
            ) : (
              <p>No task-ready data. Missing telemetry is not success.</p>
            )}
            <button type="button" className="st-btn sm" onClick={() => props.navigate('context')}>Inspect context provenance</button>
          </section>
        </>
      )}
      <section className="st-card ui-pad">
        <h3>Regression guard</h3>
        <p>Frozen fixtures are separate from live user quality.</p>
        {r ? (
          <>
            <p>
              {r.status === 'no_cases' || !r.evaluated_cases
                ? 'Not measured'
                : r.passed && !r.regressed
                  ? 'Pass'
                  : 'Fail'}{' '}
              · {r.evaluated_cases} cases · {stamp(r.completed_at)}
            </p>
            <p>
              F1@{r.k}: {percentage(r.f1_at_k, r.evaluated_cases)} · hit rate{' '}
              {percentage(r.hit_rate, r.evaluated_cases)}
            </p>
          </>
        ) : (
          <p>Not measured</p>
        )}
        <p>
          {s.retrieval?.evals_in_window ?? 'Unknown'} evaluations ·{' '}
          {s.retrieval?.regressions_in_window ?? 'Unknown'} regressions.
        </p>
      </section>
      <section className="st-card ui-pad">
        <h3>Operational traffic</h3>
        <p className="ui-muted ui-small">Traffic counts are not quality scores. CLI probes remain separate.</p>
        {s.traffic_14d?.length ? (
          <StackedBars title="Recalls per day by way in" labels={s.traffic_14d.map((v) => v.day.slice(5))}
            series={[{ name: 'Hooks', color: 'var(--series-1)', values: s.traffic_14d.map((v) => v.hook) }, { name: 'Managed runs', color: 'var(--series-3)', values: s.traffic_14d.map((v) => v.run) },
              { name: 'MCP', color: 'var(--series-7)', values: s.traffic_14d.map((v) => v.mcp) }, { name: 'CLI', color: 'var(--series-2)', values: s.traffic_14d.map((v) => v.cli) }]} />
        ) : <p>Traffic not reported</p>}
      </section>
    </>
  )
}

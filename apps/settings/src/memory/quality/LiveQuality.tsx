import { useState } from 'react'
import type { MemoryLiveQuality, MemoryLiveQualityStats } from './source-types'
import { label, percentage, stamp } from '../health/model'
export function RecallStats({ data: s }: { data: MemoryLiveQualityStats }) {
  return (
    <div>
      <p>
        {s.recalls} recalls · injected {s.recalls_with_items} ({percentage(s.injected_rate, s.recalls)}) ·
        empty {s.empty_recalls} ({percentage(s.empty_rate, s.recalls)}) · degraded {s.degraded_recalls} (
        {percentage(s.degraded_share, s.recalls)}).
      </p>
      <p>
        Rerank timeouts {s.rerank.timed_out} / {s.rerank.requested} (
        {percentage(s.rerank.timeout_share, s.rerank.requested)}); p95 {s.rerank.latency_p95_ms ?? 'unknown'}{' '}
        ms / {s.rerank.latency_samples} latency samples.
      </p>
      <p>
        Cache hits {s.cache_hits} ({percentage(s.cache_hit_rate, s.recalls)}). Rerank applied{' '}
        {s.rerank.applied}; top changed {s.rerank.top_changed} / {s.rerank.top_change_eligible}.
      </p>
      <ul>
        {s.empty_reasons.map((v, i) => (
          <li key={i}>
            Empty: {label(v.reason)} — {v.recalls}
          </li>
        ))}
        {s.degradation.map((v, i) => (
          <li key={`d${i}`}>
            Degradation: {label(v.stage)} / {label(v.reason)} — {v.recalls}
          </li>
        ))}
      </ul>
    </div>
  )
}
export function LiveQuality({ data }: { data?: MemoryLiveQuality | null }) {
  const [days, setDays] = useState(7)
  if (!data)
    return (
      <section>
        <h3>Live recall quality</h3>
        <p>Not reported</p>
      </section>
    )
  const window = data.rolling.find((v) => v.window_days === days),
    ab = data.causal_ab
  const abstain = ab.status === 'no_data' || ab.conclusion === 'no_data'
  const savings = (v: number | null) =>
    abstain || v === null ? 'Not measured' : `${(Math.abs(v) * 100).toFixed(1)}% ${v < 0 ? 'more' : 'less'}`
  return (
    <section aria-label="Live recall quality">
      <h3>Live recall quality</h3>
      <label>
        Live quality window
        <select value={days} onChange={(e) => setDays(Number(e.target.value))}>
          {[1, 7, 30].map((d) => (
            <option key={d} value={d}>
              {d} days
            </option>
          ))}
        </select>
      </label>
      {window ? (
        <>
          <RecallStats data={window.totals} />
          <h4>By client</h4>
          {window.by_client.map((v, i) => (
            <article key={i}>
              <h5>{v.client ?? 'Unrecorded client'}</h5>
              <RecallStats data={v} />
            </article>
          ))}
          <h4>By agent</h4>
          {window.by_agent.map((v, i) => (
            <article key={i}>
              <h5>{v.agent ?? 'Unrecorded agent'}</h5>
              <RecallStats data={v} />
            </article>
          ))}
        </>
      ) : (
        <p>This window was not reported.</p>
      )}
      <section>
        <h4>Shadow causal A/B</h4>
        <p>
          {abstain
            ? 'No data — insufficient outcome-bearing sessions'
            : `Conclusion: ${label(ab.conclusion)}`}
          . Minimum {ab.min_sessions_per_arm} per arm. Completed {stamp(ab.completed_at)}. This evaluation has
          its own observation window.
        </p>
        <p>
          Token savings: {savings(ab.token_savings_ratio)} · exploration savings:{' '}
          {savings(ab.explore_savings_ratio)} · pass-rate lift:{' '}
          {abstain || ab.pass_rate_lift === null
            ? 'Not measured'
            : `${(ab.pass_rate_lift * 100).toFixed(1)} percentage points`}
          .
        </p>
        {(['injected', 'withheld'] as const).map((k) => (
          <p key={k}>
            {k === 'injected' ? 'Memory injected' : 'Withheld control'}: {ab.arms[k].sessions} sessions,{' '}
            {ab.arms[k].outcome_sessions} with outcomes; {ab.arms[k].token_sessions} token /{' '}
            {ab.arms[k].effort_sessions} effort / {ab.arms[k].evaluated_sessions} evaluation samples.
          </p>
        ))}
      </section>
      <details>
        <summary>Daily recall and degradation counts</summary>
        {data.daily.map((d) => (
          <article key={d.day}>
            <h4>{d.day} UTC</h4>
            <RecallStats data={d.totals} />
          </article>
        ))}
      </details>
    </section>
  )
}

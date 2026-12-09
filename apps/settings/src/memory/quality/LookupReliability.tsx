import type { LookupReliability } from '../types'
const percent = (value: number | null) => value === null ? 'Not measured' : `${(100 * value).toFixed(1)}%`
const names: Record<string, string> = { 'memory.embedding': 'Search model', 'memory.rerank': 'Ranking model', 'memory.learned_rerank': 'Trained ranking model' }
const classes: Record<string, string> = { timeout: 'Timed out', unavailable: 'Unavailable', invalid_output: 'Invalid response', quota: 'Rate limited', busy: 'Busy', credentials: 'Credential problem', cancelled: 'Cancelled', configuration_changed: 'Settings changed', policy_denied: 'Blocked by policy', unknown: 'Cause unknown', unrecorded: 'Cause was not recorded', interrupted: 'Interrupted', rejected: 'Request rejected' }
export function LookupReliabilityPanel({ value: v }: { value: LookupReliability }) {
  return <section className="ui-score-block" aria-label="Lookup reliability">
    <h4>Lookup reliability</h4>
    <p>From {v.window_start} to {v.window_end} (UTC). Includes deliberate and automatic lookups.</p>
    <p>{v.requests} lookups; {v.failed} failed ({percent(v.failure_rate)} of completed lookups).
      {' '}{v.degraded} returned fallback results ({percent(v.degraded_rate)} of successful lookups).</p>
    <p>Fallback keeps word matches and any available vector results when the search or ranking model fails.</p>
    {(v.interrupted > 0 || v.pending > 0) && <p>{v.interrupted} interrupted lookups have an unknown outcome; {v.pending} are still running. These are excluded from completed rates.</p>}
    <table className="st-table"><thead><tr><th>Model</th><th>Failures</th><th>Reasons</th></tr></thead>
      <tbody>{Object.entries(v.providers).map(([name, p]) => <tr key={name}>
        <th>{names[name] ?? name}</th><td>{p.failed} of {p.completed} ({percent(p.failure_rate)})</td>
        <td>{Object.entries(p.failure_classes).map(([reason, c]) => `${classes[reason] ?? reason}: ${c.count} (${percent(c.rate)})`).join('; ') || 'None recorded'}</td>
      </tr>)}</tbody></table>
    <p>Alarm above {percent(v.thresholds.failure_rate)} failed lookups or model calls, or {percent(v.thresholds.degraded_rate)} fallback results, after {v.thresholds.minimum_calls} completed calls. Interrupted lookups also raise an alarm.</p>
    <p role="status">{Object.values(v.alarms).some(Boolean) ? 'Lookup reliability needs attention.' : 'No lookup reliability alarm in this window.'}</p>
  </section>
}

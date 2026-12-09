/** Current lifecycle by delivery day, kept separate from scored daily summaries. */
export interface GradeDay {
  from: string
  eligible: number
  final: number
  queued: number
  submitted: number
  judged: number
  unknown: number
  failed: number
  owner_reviewed: number
  oldest_backlog_age_seconds: number | null
  reasons: Record<string, number>
  lineage: { provider: string | null; model: string | null; model_revision: string | null; rubric_sha256: string | null }[]
}
const keys = ['eligible', 'final', 'queued', 'submitted', 'judged', 'unknown', 'failed', 'owner_reviewed'] as const
export function gradeDays(raw: unknown): GradeDay[] | undefined {
  if (!Array.isArray(raw) || raw.length > 7) return undefined
  const object = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v)
  const count = (v: unknown) => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0
  if (!raw.every(d => object(d) && d.contract === 'memory.grade-lifecycle/v1' && typeof d.from === 'string'
    && keys.every(k => count(d[k])) && (d.oldest_backlog_age_seconds === null || typeof d.oldest_backlog_age_seconds === 'number' && Number.isFinite(d.oldest_backlog_age_seconds) && d.oldest_backlog_age_seconds >= 0)
    && object(d.reasons) && Object.values(d.reasons).every(count)
    && Array.isArray(d.lineage) && d.lineage.every(l => object(l) && ['provider', 'model', 'model_revision', 'rubric_sha256'].every(k => l[k] === null || typeof l[k] === 'string')))) return undefined
  return raw as GradeDay[]
}
export function GradeLifecycle({ days }: { days?: GradeDay[] }) {
  if (!days) return null
  return <section aria-label="Daily memory grades">
    <h4>Daily memory grades</h4>
    <p>Delivery occurrences by UTC day; repeated deliveries can share one session grade. These are current lifecycle observations, not historical daily precision.</p>
    <table><thead><tr><th>Day</th><th>Eligible</th><th>Final</th><th>Queued / submitted</th><th>Judged / unknown</th><th>Failed</th><th>Owner reviewed</th></tr></thead>
      <tbody>{days.map(d => <tr key={d.from}><th>{d.from.slice(0, 10)}</th><td>{d.eligible}</td><td>{d.final}</td><td>{d.queued} / {d.submitted}</td><td>{d.judged} / {d.unknown}</td><td>{d.failed}</td><td>{d.owner_reviewed}</td></tr>)}</tbody></table>
    <p>Independent AI review and daily precision: unavailable without a review tied to this daily cohort. Historical audits do not fill this gap. Owner labels are optional and separate.</p>
    <p>A missing final handoff needs client or host completion evidence to distinguish an open session from lost capture.</p>
    {days.map(d => <details key={d.from}><summary>{d.from.slice(0, 10)} lifecycle and lineage</summary>
      <p>Oldest queued or submitted item: {d.oldest_backlog_age_seconds === null ? 'none observed' : `${Math.round(d.oldest_backlog_age_seconds / 3600 * 10) / 10} hours`}. Recovery target: six hours when evaluable traffic exists.</p>
      <ul>{Object.entries(d.reasons).map(([reason, n]) => <li key={reason}>{reason.replaceAll('_', ' ')}: {n}</li>)}</ul>
      {d.lineage.map((l, i) => <p key={i}>{l.provider} / {l.model} / {l.model_revision}; rubric: {l.rubric_sha256 ?? 'not retained for this label'}</p>)}
    </details>)}
  </section>
}

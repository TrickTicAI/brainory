import { useState } from 'react'
import { HistoricalGraderReview } from './HistoricalGraderReview'
import { MemoryError, supports } from '../client'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
import { MutationStatus, useMutation } from '../mutation'

const path = '/quality/grader-audit'
const verdicts = ['positive', 'negative', 'mixed', 'unknown'] as const
type Verdict = typeof verdicts[number]
interface Sample { id: string; query: string; memory: string; outcome: string | null; owner_verdict: Verdict | null }
interface Report { cases: Sample[]; sampling: string }
export function GraderAudit(props: PanelProps) {
  if (!supports(props.caps, 'GET', path)) return null
  return <Samples {...props} />
}
function Samples(props: PanelProps) {
  const data = useResource(`grader-audit:${props.caps.scope.binding_id}`, async signal => {
    const value = (await props.client.request<Report>(path, signal)).data
    if (!value || !Array.isArray(value.cases) || value.cases.length > 20 || typeof value.sampling !== 'string'
      || value.cases.some(c => !c || ![c.id, c.query, c.memory].every(v => typeof v === 'string')
        || (c.outcome !== null && typeof c.outcome !== 'string')
        || (c.owner_verdict !== null && !verdicts.includes(c.owner_verdict)))) throw new MemoryError('upstream_invalid_response')
    return value
  })
  return <section aria-label="Check the memory grader" className="st-card ui-pad">
    <h3>Check the memory grader</h3>
    <p>Grade the delivered advice against the work shown below. Useful means the outcome shows the advice applied; not useful means a concrete mismatch or harmful advice. Missing evidence means cannot tell. The machine's original verdict is hidden to avoid influencing your judgment.</p>
    <p>Owner grading is optional. Your audit labels preserve the original judgments and do not change the live calibration. No owner review is needed to read the historical AI evidence.</p>
    <HistoricalGraderReview />
    {data.loading && <p role="status">Loading review samples…</p>}
    {data.error !== undefined && <Failure error={data.error} retry={data.refresh} />}
    {data.data && <><p className="ui-muted ui-small">{data.data.sampling}</p>
      {!data.data.cases.length && <p>No eligible samples are available for this project.</p>}
      {data.data.cases.map(sample => <Review key={sample.id + ':' + sample.owner_verdict} sample={sample} {...props} refresh={data.refresh} />)}
    </>}
    <button className="st-btn sm" onClick={data.refresh}>Reload samples</button>
  </section>
}
function Review({ sample, refresh, ...props }: PanelProps & { sample: Sample; refresh: () => void }) {
  const [verdict, setVerdict] = useState<Verdict | ''>('')
  const mutation = useMutation(props.client, refresh, refresh)
  const canEdit = supports(props.caps, 'POST', path + '/{id}') && !props.caps.scope.read_only && !!props.caps.fence
  return <details className="ui-score-block"><summary>{sample.owner_verdict ? 'Reviewed: ' + sample.owner_verdict : 'Not owner graded (optional)'} · {sample.query.slice(0, 100)}</summary>
    <p><strong>Request</strong></p><pre style={{ whiteSpace: 'pre-wrap' }}>{sample.query}</pre>
    <p><strong>Delivered advice</strong></p><pre style={{ whiteSpace: 'pre-wrap' }}>{sample.memory}</pre>
    <p><strong>Recorded outcome (partial)</strong></p><pre style={{ whiteSpace: 'pre-wrap' }}>{sample.outcome || 'No outcome retained'}</pre>
    <label>Your grade <select value={verdict} disabled={!canEdit || mutation.pending} onChange={event => setVerdict(event.target.value as Verdict | '')}>
      <option value="">Choose a grade</option><option value="positive">Useful</option><option value="negative">Not useful</option><option value="mixed">Mixed</option><option value="unknown">Cannot tell</option>
    </select></label>
    <button className="st-btn sm" disabled={!canEdit || !verdict || mutation.pending} onClick={() => {
      if (props.caps.fence && verdict) void mutation.run({ method:'POST', path:path + '/' + encodeURIComponent(sample.id),
        body:{verdict}, key:crypto.randomUUID(), fence:props.caps.fence })
    }}>Save my grade</button>
    <MutationStatus mutation={mutation} client={props.client} />
  </details>
}

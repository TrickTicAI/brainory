import type { Applicability } from '../types'
export function ApplicabilityEvidence({ value }: { value?: Applicability }) {
  if (!value)
    return <p>Legacy workspace provenance unavailable. No current-worktree applicability is inferred.</p>
  return (
    <dl className="memory-operational-facts">
      <dt>Applicability</dt>
      <dd>
        {value.kind} · {value.stale ? 'Historical / stale' : 'Freshness unverified'}
        {value.dirty ? ' · dirty tree' : ''}
      </dd>
      <dt>Workspace</dt>
      <dd>{value.workspace_id ?? 'Unavailable'}</dd>
      <dt>Observed commit</dt>
      <dd>{value.commit ?? 'Unavailable'}</dd>
      <dt>Observation</dt>
      <dd>{value.observation_id ?? 'Unavailable'}</dd>
      <dt>Provenance</dt>
      <dd>{value.provenance}</dd>
    </dl>
  )
}

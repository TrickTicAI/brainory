import type { PanelProps } from '../registry'
import { ROOT } from '../client'
import { Failure, useResource } from '../resource'
import { Action, available, checked } from '../settings/operations'
import { type DataJob, validJob } from './types'
import { Download } from './Download'
export function Jobs(props: PanelProps & { generation: number }) {
  const { client, caps, generation } = props
  const jobs = useResource(`data-jobs:${generation}`, async (signal) => {
    if (!available(caps, 'GET', `${ROOT}/data/jobs`)) return null
    const d = (await client.request<{ items: DataJob[] }>('/data/jobs?limit=50', signal)).data
    return checked(d, Array.isArray(d?.items) && d.items.length <= 50 && d.items.every(validJob))
  })
  if (jobs.data === null) return null
  return (
    <section className="st-card ui-pad">
      <div className="ui-row-head"><h3>Progress &amp; history</h3>
      <button type="button" className="st-btn sm" onClick={jobs.refresh}>Refresh data jobs</button></div>
      {jobs.loading && <p>Loading data jobs…</p>}
      {jobs.error !== undefined && <Failure error={jobs.error} retry={jobs.refresh} />}
      {jobs.data?.items.length === 0 && <p>No export or erasure jobs yet.</p>}
      {jobs.data?.items.map((j) => (
        <article className="memory-operation" key={`${j.id}:${j.revision}`}>
          <h4>
            {j.operation === 'erase' ? 'Permanent erasure' : 'Export'} · {j.state}
          </h4>
          <p>
            Receipt {j.id} · updated {j.updated_at}
          </p>
          {j.progress.map((p) => (
            <p key={p.family}>
              {p.family}: {p.state} · {p.completed} / {p.total ?? 'unknown'}
            </p>
          ))}
          <p>Active store: {j.active_store}</p>
          <p>Backup retention: {j.backup_retention}</p>
          <p>Managed client copies: {j.managed_copies}</p>
          <p>External copies: {j.external_copies}</p>
          <p>Model artifacts: {j.model_artifacts}</p>
          {j.operation === 'erase' && (
            <p>
              The erasure fence remains active during partial cleanup. There is no Undo; retained backups are
              not proof of active-store failure.
            </p>
          )}
          <Action
            {...props}
            value={j}
            action="retry"
            label="Retry data job"
            path={`/data/jobs/${encodeURIComponent(j.id)}/retry`}
            source={`${ROOT}/data/jobs/{id}/retry`}
            disabled={!['failed', 'partial', 'external_pending'].includes(j.state)}
            body={{ expected_revision: j.revision }}
            refresh={jobs.refresh}
          />
          {j.operation === 'export' && <Download {...props} job={j} refresh={jobs.refresh} />}
        </article>
      ))}
    </section>
  )
}

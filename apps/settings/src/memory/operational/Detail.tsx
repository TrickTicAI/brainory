import { useState } from 'react'
import { CloseIcon, RefreshIcon } from '../../icons'
import { When } from '../../ui/parts'
import type { PanelProps } from '../registry'
import { Failure } from '../resource'
import { useReview } from '../review/useReview'
import { Actions } from './Actions'
import { reload, validationLabel } from './client'
import { ApplicabilityEvidence } from './Evidence'
import { revision, title, type Family, type Operational, type Pointer, type Procedure } from './types'
export function OperationalDetail({
  initial,
  family,
  cursor,
  back,
  client,
  caps,
  openItem,
  navigate,
}: PanelProps & { initial: Operational; family: Family; cursor?: string; back: () => void }) {
  const review = useReview(initial, (signal) => reload(client, family, initial.id, cursor, signal))
  const [reviewVersion, reviewed] = useState(0)
  const item = review.current
  if (review.denied)
    return (
      <section>
        <button onClick={back}>Back to list</button>
        <p>Protected operational evidence was cleared. Refresh the authorized list to continue.</p>
      </section>
    )
  return (
    <section aria-label="Operational detail" className="ui-op">
      <div className="ui-row-head">
        <button type="button" className="st-btn sm ghost" onClick={back}>Back to list</button>
        <button type="button" className="st-btn sm ghost" aria-label="Close" onClick={back}><CloseIcon size={14} /></button>
      </div>
      <h3 className="ui-op-title">{title(item)}</h3>
      <p className="ui-muted ui-small">
        {item.scope.type} · {item.scope.id} · {item.status} · updated <When at={item.updated_at} />
      </p>
      <div className="ui-inline">
        <button type="button" className="st-btn sm" disabled={review.loading} onClick={() => void review.reload()}>
          <RefreshIcon size={13} />Refresh operational evidence
        </button>
        {item.memory_item_id && (
          <button type="button" className="st-btn sm" data-memory-id={item.memory_item_id} onClick={() => openItem(item.memory_item_id!)}>
            Open shared memory detail
          </button>
        )}
        <button type="button" className="st-btn sm ghost" onClick={() => navigate('review')}>Open Review</button>
      </div>
      {review.loading && <p role="status">Checking current revision…</p>}
      {review.error !== undefined && <Failure error={review.error} retry={() => void review.reload()} />}
      {review.comparison && (
        <aside>
          <h4>Review refreshed evidence</h4>
          <p>
            Displayed revision {revision(item) ?? 'unavailable'} → current revision{' '}
            {revision(review.comparison) ?? 'unavailable'}.
          </p>
          {family === 'pointers' ? (
            <PointerEvidence pointer={review.comparison as Pointer} />
          ) : (
            <ProcedureEvidence procedure={review.comparison as Procedure} />
          )}
          <button
            onClick={() => {
              review.accept()
              reviewed((n) => n + 1)
            }}
          >
            Use refreshed evidence
          </button>
        </aside>
      )}
      {family === 'pointers' ? (
        <PointerEvidence pointer={item as Pointer} />
      ) : (
        <ProcedureEvidence procedure={item as Procedure} />
      )}
      <details className="ui-more">
        <summary>Where this was seen</summary>
        <p className="ui-small">Revision: {revision(item) ?? 'Unavailable; actions disabled'}</p>
        <ApplicabilityEvidence value={item.applicability} />
      </details>
      <Actions
        client={client}
        caps={caps}
        item={item}
        family={family}
        reviewVersion={reviewVersion}
        invalidate={review.deny}
        changed={() => void review.reload(true)}
      />
    </section>
  )
}
export function PointerEvidence({ pointer: p }: { pointer: Pointer }) {
  const v = p.latest_validation
  return (
    <>
      <h4>Points to</h4>
      <p className="ui-small ui-muted">
        Resolver {p.resolver_kind}: {p.resolver_target_id} · host {p.host_state ?? 'availability unverified'}
      </p>
      <ul className="ui-op-paths">
        {p.paths.map((path) => (
          <li key={path}>{path}</li>
        ))}
        {p.object_refs.map((r) => (
          <li key={`${r.type}:${r.id}`}>
            {r.type}: {r.id}
          </li>
        ))}
      </ul>
      {p.broken_reason && <p>Target explanation: {p.broken_reason}</p>}
      <p role="status">{validationLabel(p)}</p>
      {v && (
        <>
          <dl className="memory-operational-facts">
            <dt>Validation</dt>
            <dd>
              {v.id} · {v.status} · evidence {v.evidence_status}
            </dd>
            <dt>Evidence revision</dt>
            <dd>{v.pointer_revision_id}</dd>
            <dt>Host / observation</dt>
            <dd>
              {v.host_id ?? 'Unavailable'} / {v.project_observation_id ?? 'Unavailable'}
            </dd>
            <dt>Requested / completed</dt>
            <dd>
              {v.requested_at} / {v.completed_at ?? 'Not completed'}
            </dd>
          </dl>
          <ApplicabilityEvidence value={v.applicability} />
          <ul>
            {v.targets.map((t) => (
              <li key={t.target_id}>
                {t.target_id}: {t.status} · {t.reason_code.replaceAll('_', ' ')}
                {t.canonical_path && <p>{t.canonical_path}</p>}
                <p>Fingerprint: {t.evidence_fingerprint ?? 'Unavailable'}</p>
              </li>
            ))}
          </ul>
        </>
      )}
      <p>
        A matched target on another host or worktree does not establish current-checkout evidence. Refresh
        after reconnecting an offline host.
      </p>
    </>
  )
}
export function ProcedureEvidence({ procedure: p }: { procedure: Procedure }) {
  const outcomes = p.outcomes ?? (p.latest_outcome ? [p.latest_outcome] : [])
  return (
    <>
      <h4>Owned linkage</h4>
      <p>Skill version: {p.skill_version_id ?? 'Unavailable'}</p>
      <p>Workflow resource: {p.workflow_resource_id ?? 'Unavailable'}</p>
      <p>
        Source adapter: {p.linkage_state ?? 'Availability unverified; identifiers are retained references'}
      </p>
      <h4>Steps</h4>
      <ol className="ui-op-steps">
        {p.steps.map((s, i) => (
          <li key={i}>{s}</li>
        ))}
      </ol>
      <h4>Success criteria</h4>
      {p.success_criteria.length ? (
        <ul>
          {p.success_criteria.map((s, i) => (
            <li key={i}>{s}</li>
          ))}
        </ul>
      ) : (
        <p>No success criteria reported.</p>
      )}
      <h4>Outcome history</h4>
      <p>
        Recorded successful outcomes: {p.successful_outcomes ?? 'Unavailable'} · failed:{' '}
        {p.failed_outcomes ?? 'Unavailable'}
      </p>
      {!p.outcomes_complete && (
        <p>
          Partial history: only the outcomes supplied by this adapter are shown. Older outcomes remain
          retained at the authority.
        </p>
      )}
      {!outcomes.length && <p>No outcome evidence available.</p>}
      <ul>
        {outcomes.map((o) => (
          <li key={o.id}>
            <strong>{o.status}</strong> · run {o.run_id} · {o.created_at}
            <p>
              Step revision: {o.procedure_revision_id ?? 'Unavailable; not proof for current steps'} ·
              usefulness {o.usefulness_score ?? 'Unreported'}
            </p>
            <p>{o.notes ?? 'No notes reported'}</p>
          </li>
        ))}
      </ul>
    </>
  )
}

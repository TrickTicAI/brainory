import { useEffect, useState } from 'react'
import { MemoryError } from '../client'
import { MutationStatus, useMutation } from '../mutation'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
import {
  approvalAction,
  approvalDetail,
  canDecide,
  snapshotCandidate,
  snapshotSources,
  ownerReason,
} from './client'
import { Evidence } from './Evidence'
import type { Approval } from './types'
import { useReview } from './useReview'
export function ApprovalReview(
  props: PanelProps & { id: string; back: () => void; onStatus: (id: string, status: string) => void },
) {
  const result = useResource(props.id, (signal) => approvalDetail(props.client, props.id, signal))
  return (
    <section
      className="st-card ui-detail ui-review"
      aria-label="Delegated approval"
      tabIndex={-1}
      onKeyDown={(event) => {
        if (event.key === 'Escape') {
          event.stopPropagation()
          props.back()
        }
      }}
    >
      <button type="button" className="st-btn sm" onClick={props.back}>Back to review queue</button>
      {result.loading && <p role="status">Loading exact approval batch…</p>}
      {result.error !== undefined && <Failure error={result.error} retry={result.refresh} />}
      {result.data && <Editor {...props} initial={result.data} />}
    </section>
  )
}
function Editor({
  initial,
  client,
  caps,
  id,
  openItem,
  onStatus,
}: PanelProps & { initial: Approval; id: string; onStatus: (id: string, status: string) => void }) {
  const review = useReview(initial, (signal) => approvalDetail(client, id, signal))
  const [note, setNote] = useState('')
  const [override, setOverride] = useState(false)
  const [confirm, setConfirm] = useState<string>()
  const [now, setNow] = useState(Date.now)
  const a = review.current
  useEffect(() => onStatus(id, a.status), [id, a.status, onStatus])
  useEffect(() => {
    const deadline = Math.min(
      Date.parse(a.expires_at),
      a.delegation ? Date.parse(a.delegation.expires_at) : Infinity,
    )
    const timer = setTimeout(() => setNow(Date.now()), Math.max(0, deadline - Date.now()))
    return () => clearTimeout(timer)
  }, [a])
  const mutation = useMutation(client, review.deny, () => {
    setConfirm(undefined)
    void review.reload(true)
  })
  const uncertain = mutation.error instanceof MemoryError && mutation.error.code === 'outcome_unknown'
  const blocked = mutation.pending || review.loading || Boolean(mutation.error) || Boolean(mutation.reply)
  const allowed = (action: string) =>
    canDecide(caps, a, 'review-requests', action) &&
    approvalAction(a, action, Math.max(now, Date.now())) &&
    (!['approve', 'execute'].includes(action) ||
      a.candidates.every(
        (entry) =>
          entry.snapshot.candidate.sensitivity !== 'secret_prohibited' && entry.snapshot.sources.length > 0,
      ))
  const act = (action: string) => {
    if (!allowed(action) || !caps.fence || blocked) return
    void mutation.run({
      method: 'POST',
      path: `/review-requests/${encodeURIComponent(id)}/${action}`,
      key: crypto.randomUUID(),
      revision: a.revision,
      fence: caps.fence,
      body: {
        expected_revision: a.revision,
        batch_digest: a.batch_digest,
        expires_at: a.expires_at,
        fencing_token: a.fencing_token,
        decision_note: note,
        allow_low_quality_override: override,
        candidate_ids: a.candidates.map((c) => c.candidate_id),
        ...(action === 'execute' ? { delegation_id: a.delegation?.id } : {}),
      },
    })
  }
  if (review.denied)
    return <p role="alert">Approval access changed. Protected content was cleared. Reload the authorized scope.</p>
  return (
    <>
      <h3 className="ui-detail-title">Exact batch for {a.requesting_agent_label}</h3>
      <p>
        Status:{' '}
        {Date.parse(a.expires_at) <= now && ['pending', 'approved'].includes(a.status)
          ? 'expired — refresh for authoritative status'
          : a.status}
      </p>
      <p>
        Request {a.id} · executor {a.requesting_agent_token_id} · {a.candidate_count} candidates
      </p>
      <p>Batch digest: {a.batch_digest}</p>
      <p>
        Expires: {a.expires_at} · requested: {a.requested_at}
      </p>
      <p>
        This decision authorizes only these frozen candidates for the named executor. It grants no general
        promotion authority. Changed content, sources, scope or expiry requires renewed owner review.
      </p>
      {a.stale_reason && <p>Batch cannot execute: {a.stale_reason}</p>}
      {a.decision_note && <p>Decision: {a.decision_note}</p>}
      <ul className="memory-list">
        {a.candidates.map((entry) => (
          <li key={entry.candidate_id}>
            <h4>{entry.snapshot.candidate.title}</h4>
            <p>
              {entry.candidate_id} · snapshot {entry.snapshot_digest}
            </p>
            <div className="memory-content">{entry.snapshot.candidate.content}</div>
            <p>
              Scope {snapshotCandidate(entry).scope.type}: {snapshotCandidate(entry).scope.id} ·{' '}
              {entry.snapshot.candidate.sensitivity}
            </p>
            {ownerReason(snapshotCandidate(entry)) && (
              <p>Owner required: {ownerReason(snapshotCandidate(entry))}</p>
            )}
            {entry.low_quality && <p>Low quality: review the rationale before any deliberate override.</p>}
            <Evidence sources={snapshotSources(entry)} reviews={[]} />
            <details className="memory-extra-filters">
              <summary>Inspect full frozen snapshot</summary>
              <div className="memory-content">{JSON.stringify(entry.snapshot, null, 2)}</div>
            </details>
          </li>
        ))}
      </ul>
      {a.delegation && (
        <p>
          Delegation {a.delegation.id}: {a.delegation.status} · {a.delegation.action} · approved by{' '}
          {a.delegation.approved_by_user_id} through {a.delegation.approval_channel} · expires{' '}
          {a.delegation.expires_at}
        </p>
      )}
      {a.receipt && (
        <section aria-label="Execution receipt">
          <h4>Execution receipt</h4>
          <p>
            {a.receipt.id} · executed {a.receipt.executed_at} by {a.receipt.executed_by_actor_id}
          </p>
          <p>Executed digest: {a.receipt.batch_digest}</p>
          <p>{a.receipt.promoted_candidate_ids.length} candidates committed atomically.</p>
          {a.receipt.promoted_item_ids.map((item) => (
            <button type="button" className="st-btn sm" key={item} data-memory-id={item} onClick={() => openItem(item)}>
              Open accepted memory {item}
            </button>
          ))}
        </section>
      )}
      <label>
        Approval decision note
        <textarea value={note} onChange={(e) => setNote(e.target.value)} />
      </label>
      {a.candidates.some((c) => c.low_quality) && (
        <label>
          <input type="checkbox" checked={override} onChange={(e) => setOverride(e.target.checked)} />
          Deliberately allow the displayed low-quality candidates
        </label>
      )}
      <div className="memory-actions">
        {['approve', 'reject', 'revoke', 'execute'].map((action) => (
          <button type="button" className="st-btn sm"
            key={action}
            disabled={
              !allowed(action) ||
              blocked ||
              (action === 'approve' && a.candidates.some((c) => c.low_quality) && !override)
            }
            onClick={() => setConfirm(action)}
          >
            {action[0].toUpperCase() + action.slice(1)} exact batch
          </button>
        ))}
      </div>
      {!allowed('execute') && (
        <p>
          Execution needs the separately authorized executor and an active, unchanged delegation. Owner approval
          alone does not grant execution.
        </p>
      )}
      {confirm && (
        <section
          aria-label="Confirm batch decision"
          onKeyDown={(event) => {
            if (event.key === 'Escape') {
              event.stopPropagation()
              setConfirm(undefined)
            }
          }}
        >
          <h4>Confirm {confirm} exact batch</h4>
          <p>
            {a.candidate_count} candidates · digest {a.batch_digest} · expiry {a.expires_at}. Any batch failure
            must leave every candidate unchanged.
          </p>
          <button type="button" className="st-btn sm" disabled={blocked || !allowed(confirm)} onClick={() => act(confirm)}>
            Confirm {confirm} batch
          </button>
          <button type="button" className="st-btn sm" onClick={() => setConfirm(undefined)}>Cancel batch decision</button>
        </section>
      )}
      <MutationStatus mutation={mutation} client={client} />
      <button type="button" className="st-btn sm" disabled={mutation.pending || uncertain || review.loading} onClick={() => void review.reload()}>
        Refresh batch for renewed review
      </button>
      {review.loading && <p role="status">Checking current batch…</p>}
      {review.error !== undefined && <Failure error={review.error} retry={() => void review.reload()} />}
      {review.comparison && (
        <section aria-label="Compare approval revision">
          <h4>Refreshed batch</h4>
          <p>
            Status {review.comparison.status} · digest {review.comparison.batch_digest} · expires{' '}
            {review.comparison.expires_at}
          </p>
          <p>
            {review.comparison.stale_reason ??
              'Review the refreshed snapshots before a new decision. Your note is retained.'}
          </p>
          <button type="button" className="st-btn sm"
            onClick={() => {
              review.accept()
              mutation.clear()
              setConfirm(undefined)
              setOverride(false)
            }}
          >
            Inspect refreshed batch
          </button>
        </section>
      )}
    </>
  )
}

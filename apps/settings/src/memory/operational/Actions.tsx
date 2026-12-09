import { useState } from 'react'
import { MemoryError } from '../client'
import { MutationStatus, useMutation } from '../mutation'
import type { PanelProps } from '../registry'
import { canAct, repairPaths, validOutcome } from './client'
import { revision, type Family, type Operational, type Pointer, type Procedure } from './types'
export function Actions({
  client,
  caps,
  item,
  family,
  invalidate,
  changed,
  reviewVersion,
}: Pick<PanelProps, 'client' | 'caps'> & {
  item: Operational
  family: Family
  invalidate: () => void
  changed: () => void
  reviewVersion: number
}) {
  const mutation = useMutation(client, invalidate, changed)
  const [paths, setPaths] = useState('paths' in item ? item.paths.join('\n') : '')
  const [reason, setReason] = useState(''),
    [preview, setPreview] = useState<string[]>()
  const [run, setRun] = useState(''),
    [status, setStatus] = useState('partial'),
    [score, setScore] = useState('0'),
    [notes, setNotes] = useState('')
  const [error, setError] = useState('')
  const [submittedReview, setSubmittedReview] = useState(-1)
  const blocked = mutation.pending || Boolean(mutation.reply) || Boolean(mutation.error)
  const submit = (action: string, body: unknown) => {
    if (blocked || !canAct(caps, item, family, action)) return
    setSubmittedReview(reviewVersion)
    void mutation.run({
      method: 'POST',
      path: `/${family}/${encodeURIComponent(item.id)}/${action}`,
      body,
      revision: revision(item),
      key: crypto.randomUUID(),
      fence: caps.fence!,
    })
  }
  const p = item as Pointer,
    proc = item as Procedure
  return (
    <section aria-label="Operational actions">
      <p>
        Effective mode: {caps.fence?.mode ?? 'Unverified'}
        {caps.fence?.paused ? ' · capture paused' : ''}. These explicit content actions do not change
        inherited capture policy.
      </p>
      {!item.memory_item_id && (
        <p>Pending owner review. Open Review to promote the candidate before operational actions.</p>
      )}
      {!caps.coverage_complete && (
        <p>Action enforcement is unavailable until authority coverage is verified.</p>
      )}
      {family === 'pointers' ? (
        <>
          <button
            disabled={
              blocked ||
              !canAct(caps, item, family, 'validations') ||
              p.host_state === 'offline' ||
              ['pending', 'running'].includes(p.latest_validation?.status ?? '')
            }
            onClick={() => submit('validations', {})}
          >
            Validate pointer
          </button>
          <p>Validation uses the owned resolver host. A queued request is not validated evidence.</p>
          <fieldset disabled={blocked || !canAct(caps, item, family, 'repair')}>
            <legend>Repair pointer targets</legend>
            <label>
              Replacement paths
              <textarea
                value={paths}
                maxLength={33000}
                onChange={(e) => {
                  setPaths(e.target.value)
                  setPreview(undefined)
                }}
              />
            </label>
            <label>
              Repair reason
              <input
                value={reason}
                maxLength={1000}
                onChange={(e) => {
                  setReason(e.target.value)
                  setPreview(undefined)
                }}
              />
            </label>
            <button
              onClick={() => {
                try {
                  const next = repairPaths(paths)
                  if (
                    !reason.trim() ||
                    next.length + p.object_refs.length === 0 ||
                    next.length + p.object_refs.length > 64
                  )
                    throw Error('Provide a repair reason and 1–64 combined targets.')
                  setPreview(next)
                  setError('')
                } catch (e) {
                  setError((e as Error).message)
                }
              }}
            >
              Review repair
            </button>
            {preview && (
              <div>
                <h4>Review replacement targets</h4>
                <p>
                  Revision {p.current_revision_id}. Old paths: {p.paths.join(', ') || 'None'}. Resolver and
                  object references stay unchanged. A new pointer revision requires fresh validation.
                </p>
                <ul>
                  {preview.map((v) => (
                    <li key={v}>{v}</li>
                  ))}
                </ul>
                <p>{reason}</p>
                <button
                  onClick={() =>
                    submit('repair', { paths: preview, object_refs: p.object_refs, reason: reason.trim() })
                  }
                >
                  Confirm repair
                </button>
              </div>
            )}
          </fieldset>
          {!canAct(caps, item, family, 'repair') && (
            <p>
              Repair unavailable: current revision, explicit permission and a verified adapter are required.
            </p>
          )}
        </>
      ) : (
        <>
          <p>
            Record observed results from an authorized run. This does not execute procedure steps, a skill, or
            shell commands.
          </p>
          <fieldset
            disabled={
              blocked ||
              !canAct(caps, item, family, 'outcomes') ||
              proc.linkage_state !== 'available' ||
              !(proc.skill_version_id || proc.workflow_resource_id) ||
              caps.fence?.mode !== 'learn' ||
              caps.fence.paused
            }
          >
            <legend>Record procedure outcome</legend>
            <label>
              Run ID
              <input value={run} maxLength={128} onChange={(e) => setRun(e.target.value)} />
            </label>
            <label>
              Outcome
              <select
                value={status}
                onChange={(e) => {
                  setStatus(e.target.value)
                  setScore('0')
                }}
              >
                {['succeeded', 'failed', 'partial', 'abandoned'].map((s) => (
                  <option key={s}>{s}</option>
                ))}
              </select>
            </label>
            <label>
              Usefulness (−1 to 1)
              <input
                type="number"
                min="-1"
                max="1"
                step="0.1"
                value={score}
                onChange={(e) => setScore(e.target.value)}
              />
            </label>
            <label>
              Step evidence and outcome notes
              <textarea value={notes} maxLength={4000} onChange={(e) => setNotes(e.target.value)} />
            </label>
            <button
              disabled={!validOutcome(run, status, score, notes)}
              onClick={() =>
                submit('outcomes', {
                  run_id: run,
                  status,
                  usefulness_score: Number(score),
                  notes,
                  metadata: { procedure_revision_id: revision(item), purpose: 'owner_observed_outcome' },
                })
              }
            >
              Record outcome
            </button>
          </fieldset>
          <p>
            Requires a current step revision, an available owned linkage and outcome permission. Learning
            feedback is unavailable in Read only, Off or paused capture. Setup and replay are not production
            success evidence.
          </p>
        </>
      )}
      {error && <p role="alert">{error}</p>}
      <MutationStatus mutation={mutation} client={client} />
      {blocked &&
        !mutation.pending &&
        !(mutation.error instanceof MemoryError && mutation.error.code === 'outcome_unknown') &&
        reviewVersion > submittedReview && (
          <button
            onClick={() => {
              mutation.clear()
              setPreview(undefined)
            }}
          >
            Review draft again
          </button>
        )}
      {mutation.error instanceof MemoryError && mutation.error.code !== 'outcome_unknown' && (
        <p>
          Refresh evidence above, compare the current revision, then explicitly accept it before submitting
          again. Your draft is retained.
        </p>
      )}
    </section>
  )
}

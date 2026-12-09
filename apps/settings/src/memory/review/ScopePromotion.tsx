import { useState } from 'react'
import { extension, MemoryError } from '../client'
import { MutationStatus, useMutation } from '../mutation'
import type { PanelProps } from '../registry'
import type { Item } from '../types'
import type { ScopePreview } from './types'
export function ScopePromotion({
  client,
  caps,
  item,
  invalidate,
  saved,
}: Pick<PanelProps, 'client' | 'caps'> & {
  item: Item
  invalidate: () => void
  saved: () => void
}) {
  const [type, setType] = useState('project')
  const [target, setTarget] = useState('')
  const previewMutation = useMutation(client, invalidate)
  const mutation = useMutation(client, invalidate, saved)
  const supported =
    item.revision !== undefined &&
    item.allowed_actions?.includes('scope_promote') &&
    Boolean(caps.fence) &&
    !caps.scope.read_only &&
    extension(caps, 'POST', '/items/{item_id}/scope-preview') &&
    extension(caps, 'POST', '/items/{item_id}/scope-promotions')
  const busy = previewMutation.pending || mutation.pending
  const unknown = [previewMutation.error, mutation.error].some(
    (e) => e instanceof MemoryError && e.code === 'outcome_unknown',
  )
  const reset = () => {
    previewMutation.clear()
    mutation.clear()
  }
  const getPreview = async () => {
    if (!supported || !caps.fence || !target.trim() || unknown) return
    mutation.clear()
    await previewMutation.run({
      method: 'POST',
      path: `/items/${encodeURIComponent(item.id)}/scope-preview`,
      key: crypto.randomUUID(),
      revision: item.revision,
      fence: caps.fence,
      body: {
        expected_revision: item.revision,
        target_scope: { type, id: target.trim() },
      },
    })
  }
  const p = previewMutation.reply?.data as ScopePreview | undefined
  const preview =
    p &&
    typeof p.id === 'string' &&
    typeof p.digest === 'string' &&
    p.digest &&
    p.expected_revision === item.revision &&
    p.target_scope?.type === type &&
    p.target_scope.id === target.trim() &&
    Array.isArray(p.affected_ids) &&
    p.affected_ids.includes(item.id) &&
    typeof p.impact === 'string' &&
    Date.parse(p.expires_at) > Date.now()
      ? p
      : undefined
  return (
    <section aria-label="Scope promotion">
      <h3>Scope promotion</h3>
      <p>Workspace facts stay scoped to their observation until an authorized promotion changes applicability.</p>
      {!supported ? (
        <p>
          Scope broadening unavailable: a compatible authority must supply preview support, revision and an
          explicit grant.
        </p>
      ) : (
        <>
          <label>
            Target scope type
            <select
              disabled={busy || unknown}
              value={type}
              onChange={(e) => {
                reset()
                setType(e.target.value)
              }}
            >
              <option value="project">Project</option>
              <option value="global_user">Owner global</option>
            </select>
          </label>
          <label>
            Target scope ID
            <input
              disabled={busy || unknown}
              value={target}
              onChange={(e) => {
                reset()
                setTarget(e.target.value)
              }}
            />
          </label>
          <button disabled={busy || unknown || !target.trim()} onClick={() => void getPreview()}>
            Preview broader applicability
          </button>
          <MutationStatus mutation={previewMutation} client={client} />
          {previewMutation.reply && !preview && (
            <p role="alert">No valid current scope preview was returned. Scope was not changed.</p>
          )}
          {preview && (
            <>
              <h4>Scope broadening preview</h4>
              <p>
                From {item.applicability?.kind ?? 'unknown applicability'} / {item.scope.type}: {item.scope.id} to{' '}
                {preview.target_scope.type}: {preview.target_scope.id}
              </p>
              <p>{preview.impact}</p>
              <p>
                Affected memories: {preview.affected_ids.join(', ')} · expires {preview.expires_at}
              </p>
              <button
                disabled={busy || Boolean(mutation.error) || Boolean(mutation.reply)}
                onClick={() => {
                  if (
                    !caps.fence ||
                    Date.parse(preview.expires_at) <= Date.now() ||
                    preview.expected_revision !== item.revision
                  ) {
                    return
                  }
                  void mutation.run({
                    method: 'POST',
                    path: `/items/${encodeURIComponent(item.id)}/scope-promotions`,
                    key: crypto.randomUUID(),
                    revision: item.revision,
                    fence: caps.fence,
                    body: {
                      preview_id: preview.id,
                      digest: preview.digest,
                      expected_revision: item.revision,
                      target_scope: preview.target_scope,
                    },
                  })
                }}
              >
                Confirm scope broadening
              </button>
            </>
          )}
          <MutationStatus mutation={mutation} client={client} />
        </>
      )}
    </section>
  )
}

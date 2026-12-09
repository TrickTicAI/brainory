import { useState } from 'react'
import { extension, MemoryError, supports } from '../client'
import { MutationStatus, useMutation } from '../mutation'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
import type { Item, Page } from '../types'
import type { Entity } from './types'
import { mergeSurvivor } from './client'
import { CloseIcon, EditIcon, MergeIcon, RecallIcon } from '../../icons'
import { KindTile, When } from '../../ui/parts'
interface Preview {
  id: string
  digest: string
  source_revision: string | number
  target_entity_id: string
  expires_at: string
  impact: string
}
export function Inspector({
  entity,
  client,
  caps,
  openItem,
  refresh,
  merged,
  links = [],
  pick,
  ask,
  close,
  series = 1,
}: Pick<PanelProps, 'client' | 'caps' | 'openItem'> & {
  entity: Entity
  refresh: () => void
  merged?: (id: string) => void
  /** This entity's loaded links: the kind of link and the thing at the other end. */
  links?: { relation: string; other: Entity; series: number }[]
  pick?: (id: string) => void
  ask?: () => void
  close?: () => void
  series?: number
}) {
  const [cursor, setCursor] = useState(''),
    [rejected, setRejected] = useState(false)
  const [name, setName] = useState(entity.canonical_name),
    [target, setTarget] = useState('')
  const [confirm, setConfirm] = useState(false),
    [preview, setPreview] = useState<Preview>(),
    [previewError, setPreviewError] = useState<unknown>()
  const mutation = useMutation(client, refresh)
  const scopeQuery = new URLSearchParams()
  if (entity.workspace_id) scopeQuery.set('workspace_id', entity.workspace_id)
  if (entity.observation_id) scopeQuery.set('observation_id', entity.observation_id)
  const scopeSuffix = scopeQuery.size ? `?${scopeQuery}` : ''
  const items = useResource(cursor, async (signal) => {
    if (!supports(caps, 'GET', '/entities/{entity_id}/items')) throw new MemoryError('coverage_incomplete')
    const page = (
      await client.request<Page<Item & { evidence_family?: string; candidate_id?: string }>>(
        `/entities/${encodeURIComponent(entity.id)}/items?limit=50${scopeQuery.size ? `&${scopeQuery}` : ''}${cursor ? `&cursor=${encodeURIComponent(cursor)}` : ''}`,
        signal,
      )
    ).data
    if (!Array.isArray(page?.items) || page.items.length > 50)
      throw new MemoryError('upstream_invalid_response')
    return page
  })
  const can = (action: string) =>
    !caps.scope.read_only &&
    Boolean(caps.fence) &&
    entity.revision !== undefined &&
    entity.allowed_actions?.includes(action)
  const blocked = mutation.pending || mutation.error !== undefined || Boolean(mutation.reply)
  const rename = async () => {
    if (!can('rename') || !caps.fence) return
    await mutation.run({
      method: 'PATCH',
      path: `/entities/${encodeURIComponent(entity.id)}${scopeSuffix}`,
      key: crypto.randomUUID(),
      revision: entity.revision,
      fence: caps.fence,
      body: { canonical_name: name.trim(), expected_revision: entity.revision },
    })
    setConfirm(false)
  }
  const mergePreview = async () => {
    if (!caps.fence) return
    setPreviewError(undefined)
    const reply = await mutation.run({
      method: 'POST',
      path: `/entities/${encodeURIComponent(entity.id)}/merge-preview${scopeSuffix}`,
      key: crypto.randomUUID(),
      revision: entity.revision,
      fence: caps.fence,
      body: { target_entity_id: target },
    })
    const p = reply?.data as Preview | undefined
    if (
      p?.id &&
      p.digest &&
      p.target_entity_id === target &&
      p.source_revision === entity.revision &&
      Date.parse(p.expires_at) > Date.now()
    ) {
      setPreview(p)
      mutation.clear()
    } else if (reply) setPreviewError(new MemoryError('upstream_invalid_response'))
  }
  const merge = async () => {
    if (!preview || !caps.fence || !can('merge')) return
    if (Date.parse(preview.expires_at) <= Date.now()) {
      setPreviewError(new MemoryError('preview_stale'))
      setPreview(undefined)
      return
    }
    const reply = await mutation.run({
      method: 'POST',
      path: `/entities/${encodeURIComponent(entity.id)}/merge${scopeSuffix}`,
      key: crypto.randomUUID(),
      revision: entity.revision,
      fence: caps.fence,
      body: {
        target_entity_id: preview.target_entity_id,
        preview_id: preview.id,
        digest: preview.digest,
        expected_revision: entity.revision,
      },
    })
    const survivor = mergeSurvivor(reply?.data, preview.target_entity_id)
    if (survivor) merged?.(survivor)
  }
  const byRelation = new Map<string, { other: Entity; series: number }[]>()
  for (const l of links) byRelation.set(l.relation, [...(byRelation.get(l.relation) ?? []), { other: l.other, series: l.series }])
  return (
    <aside aria-label="Entity inspector" className="ui-inspector">
      <div className="ui-inspector-head">
        <span className="ui-kind ui-tile" style={{ width: 38, height: 38, color: `var(--series-${series})` }} aria-hidden="true">●</span>
        <div className="ui-item-main">
          <h3>{entity.canonical_name}</h3>
          <span className="ui-muted ui-small">{entity.kind} · {entity.item_count} {entity.item_count === 1 ? 'memory' : 'memories'}{entity.updated_at ? <> · changed <When at={entity.updated_at} /></> : ''}</span>
        </div>
        {close && <button type="button" className="st-btn ghost sm" onClick={close} aria-label="Close entity inspector"><CloseIcon size={14} /></button>}
      </div>
      <div className="ui-inline ui-inspector-actions">
        {ask && <button type="button" className="st-btn primary sm" onClick={ask}><RecallIcon size={13} />Ask about it</button>}
        <a className="st-btn sm" href="#rename" onClick={(e) => { e.preventDefault(); document.getElementById(`rename-${entity.id}`)?.setAttribute('open', '') }}><EditIcon size={13} />Rename</a>
        <a className="st-btn sm" href="#merge" onClick={(e) => { e.preventDefault(); document.getElementById(`merge-${entity.id}`)?.setAttribute('open', '') }}><MergeIcon size={13} />Merge…</a>
      </div>
      {entity.workspace_id && <p className="ui-faint ui-small">Workspace {entity.workspace_id} · observation {entity.observation_id ?? 'unavailable'}</p>}
      {byRelation.size > 0 && (
        <>
          <h4 className="ui-kicker ui-detail-h">Links · {links.length}</h4>
          {[...byRelation.entries()].map(([relation, list]) => (
            <div key={relation} className="ui-relation">
              <span className="ui-muted ui-small">{relation.replaceAll('_', ' ')}</span>
              <div className="ui-chips">
                {list.map(({ other, series: s }) => (
                  <button type="button" key={other.id} className="ui-chip" onClick={() => pick?.(other.id)}>
                    <i style={{ background: `var(--series-${s})` }} />{other.canonical_name}
                  </button>
                ))}
              </div>
            </div>
          ))}
        </>
      )}
      <p className="ui-faint ui-small">Links come from the memories that mention both things; they are evidence, not verified truth.</p>
      <h4 className="ui-kicker ui-detail-h">Memories about it</h4>
      {items.loading && <p>Loading linked evidence…</p>}
      {items.error !== undefined && <Failure error={items.error} retry={items.refresh} />}
      {items.data?.items.map((i) =>
        i.evidence_family === 'candidates' ? (
          <p key={i.candidate_id}>
            {i.title} · candidate {i.candidate_id}. Open Review to inspect this proposal.
          </p>
        ) : (
          <button type="button" key={i.id} className="ui-item" data-memory-id={i.id} onClick={() => openItem(i.id)}>
            <KindTile kind={i.kind} />
            <span className="ui-item-main"><span className="ui-item-title">{i.title}</span><span className="ui-item-sub">{i.summary || i.content}</span></span>
          </button>
        ),
      )}
      {items.data && !items.data.items.length && <p>No authorized linked items on this page.</p>}
      {items.data?.next_cursor ? (
        <button type="button" className="st-btn sm" onClick={() => setCursor(items.data!.next_cursor!)}>Next linked items</button>
      ) : (
        items.data?.items.length === 50 && (
          <p>
            Showing 50 linked items; this authority supplies no continuation. Use Library to inspect further
            items.
          </p>
        )
      )}
      <button type="button" className="st-btn sm" onClick={() => setRejected(!rejected)}>Rejected-fact dependencies</button>
      {rejected && <Rejected entity={entity} client={client} caps={caps} openItem={openItem} />}
      <details className="ui-more" id={`rename-${entity.id}`}>
      <summary>Rename</summary>
      <label className="ui-filter">
        Entity name
        <input
          maxLength={200}
          value={name}
          onChange={(e) => {
            setName(e.target.value)
            setConfirm(false)
          }}
        />
      </label>
      <button type="button" className="st-btn sm"
        disabled={
          blocked || !name.trim() || !can('rename') || !supports(caps, 'PATCH', '/entities/{entity_id}')
        }
        onClick={() => setConfirm(true)}
      >
        Rename entity
      </button>
      {confirm && (
        <div>
          <p>
            Rename {entity.canonical_name} to {name}? Existing provenance remains with the entity.
          </p>
          <button type="button" className="st-btn sm" disabled={blocked} onClick={() => void rename()}>
            Confirm rename
          </button>
          <button type="button" className="st-btn sm" onClick={() => setConfirm(false)}>Cancel rename</button>
        </div>
      )}
      </details>
      <details className="ui-more" id={`merge-${entity.id}`}>
      <summary>Merge into another…</summary>
      <label className="ui-filter">
        Surviving entity ID
        <input
          maxLength={128}
          value={target}
          onChange={(e) => {
            setTarget(e.target.value)
            setPreview(undefined)
          }}
        />
      </label>
      <button type="button" className="st-btn sm"
        disabled={
          blocked ||
          !target ||
          target === entity.id ||
          !can('merge') ||
          !extension(caps, 'POST', '/entities/{id}/merge-preview')
        }
        onClick={() => void mergePreview()}
      >
        Preview entity merge
      </button>
      {!extension(caps, 'POST', '/entities/{id}/merge-preview') && (
        <p>
          Merge is unavailable: this authority does not provide a revision-bound impact preview. No entities
          will be merged without reviewed evidence.
        </p>
      )}
      {previewError !== undefined && <Failure error={previewError} />}
      {preview && (
        <div>
          <h4>Merge impact</h4>
          <p>{preview.impact}</p>
          <p>
            Survivor: {preview.target_entity_id}. Preview expires {preview.expires_at}.
          </p>
          <button type="button" className="st-btn sm"
            disabled={blocked || !supports(caps, 'POST', '/entities/{entity_id}/merge')}
            onClick={merge}
          >
            Confirm entity merge
          </button>
        </div>
      )}
      </details>
      {!can('rename') && (
        <p>Editing needs a current entity revision and an explicit content-management grant.</p>
      )}
      <MutationStatus mutation={mutation} client={client} />
      <button type="button" className="st-btn sm" onClick={refresh} disabled={mutation.pending}>
        Reload entity for renewed review
      </button>
    </aside>
  )
}
function Rejected({
  entity,
  client,
  caps,
  openItem,
}: Pick<PanelProps, 'client' | 'caps' | 'openItem'> & { entity: Entity }) {
  const result = useResource(entity.id, async (signal) => {
    if (!supports(caps, 'GET', '/graph/rejected-for')) throw new MemoryError('coverage_incomplete')
    const query = new URLSearchParams({
      entity_id: entity.id,
      scope_type: entity.scope_type,
      scope_id: entity.scope_id,
      max_depth: '1',
      limit: '50',
    })
    if (entity.workspace_id) query.set('workspace_id', entity.workspace_id)
    if (entity.observation_id) query.set('observation_id', entity.observation_id)
    const data = (
      await client.request<{
        partial?: boolean
        dependents: {
          dependent_entity_id: string
          rejection_edge_id: string
          rejection_memory_item_id?: string
        }[]
      }>(`/graph/rejected-for?${query}`, signal)
    ).data
    if (!Array.isArray(data?.dependents) || data.dependents.length > 50)
      throw new MemoryError('upstream_invalid_response')
    return data
  })
  return (
    <div>
      <h4>Rejected-fact dependencies</h4>
      {result.error !== undefined && <Failure error={result.error} retry={result.refresh} />}
      <p>
        One-hop dependencies backed by stored rejection edges. Missing evidence is unavailable, not proof that
        a claim is false.
      </p>
      {result.data?.dependents.map((d, i) => (
        <p key={i}>
          {d.dependent_entity_id} · {d.rejection_edge_id}{' '}
          {d.rejection_memory_item_id && (
            <button type="button" className="st-btn sm"
              data-memory-id={d.rejection_memory_item_id}
              onClick={() => openItem(d.rejection_memory_item_id!)}
            >
              Open rejection evidence
            </button>
          )}
        </p>
      ))}
      {result.data?.partial && <p>This bounded page is incomplete; missing paths remain unavailable.</p>}
      {result.data?.dependents.length === 0 && !result.data.partial && <p>No authorized rejected dependencies on this page.</p>}
    </div>
  )
}

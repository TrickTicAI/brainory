import { Evidence } from '../review/Evidence'
import { ScopePromotion } from '../review/ScopePromotion'
import { useEffect, useRef, useState } from 'react'
import { MemoryError, supports, type MemoryClient } from '../client'
import { Failure, useResource } from '../resource'
import { MutationStatus, useMutation } from '../mutation'
import { History } from '../history/History'
import { ApplicabilityLabel } from './Library'
import { confidences, sensitivities, type Capabilities, type Detail } from '../types'
import { ArchiveIcon, CloseIcon, EditIcon, PinIcon } from '../../icons'
import { Pill } from '../../kit'
import { KindTile, When, kindOf } from '../../ui/parts'
import { confidenceTone, confidenceWord } from './Library'
export function ItemDetail({
  client,
  caps,
  id,
  historical,
  back,
  open,
  yourData,
  invalidate,
  saved,
}: {
  client: MemoryClient
  caps: Capabilities
  id: string
  historical: boolean
  back: () => void
  open: (id: string) => void
  yourData: () => void
  invalidate: () => void
  saved: () => void
}) {
  const result = useResource(id, (signal) => client.detail(id, signal))
  const heading = useRef<HTMLHeadingElement>(null)
  useEffect(() => {
    heading.current?.focus()
  }, [id])
  return (
    <section aria-label="Memory detail" className="st-card ui-detail ui-sticky ui-fade">
      <div className="ui-detail-top">
        <h2 ref={heading} tabIndex={-1} className="ui-kicker">Memory detail</h2>
        <button type="button" className="st-btn ghost sm" onClick={back} aria-label="Back to previous view"><CloseIcon size={14} />Close</button>
      </div>
      {result.loading && <p role="status" className="ui-muted">Loading memory detail…</p>}
      {result.error !== undefined && <Failure error={result.error} retry={result.refresh} />}
      {result.data && (
        <DetailBody
          key={`${result.data.item.id}:${result.data.item.revision ?? result.data.item.updated_at}`}
          detail={result.data}
          client={client}
          caps={caps}
          historical={historical}
          open={open}
          yourData={yourData}
          refresh={result.refresh}
          invalidate={invalidate}
          saved={saved}
        />
      )}
    </section>
  )
}
function DetailBody({
  detail,
  client,
  caps,
  historical,
  open,
  yourData,
  refresh,
  invalidate,
  saved,
}: {
  detail: Detail
  client: MemoryClient
  caps: Capabilities
  historical: boolean
  open: (id: string) => void
  yourData: () => void
  refresh: () => void
  invalidate: () => void
  saved: () => void
}) {
  const [current, setCurrent] = useState(detail.item)
  const [comparison, setComparison] = useState<Detail>()
  const [comparisonError, setComparisonError] = useState<unknown>()
  const item = current
  const comparing = useRef<AbortController | undefined>(undefined)
  useEffect(() => () => comparing.current?.abort(), [])
  const [editing, setEditing] = useState(false)
  const [history, setHistory] = useState(false)
  const [confirm, setConfirm] = useState<string>()
  const [draft, setDraft] = useState({
    title: item.title,
    content: item.content,
    summary: item.summary,
    confidence: item.confidence,
    sensitivity: item.sensitivity,
    tags: Array.isArray(item.tags) ? item.tags.join(', ') : '',
  })
  const mutation = useMutation(client, invalidate, saved)
  const immutable = historical || item.is_latest === false || item.status === 'superseded'
  const allowed = (action: string) =>
    !immutable &&
    item.revision !== undefined &&
    Boolean(caps.fence) &&
    supports(caps, 'PATCH', '/items/{item_id}') &&
    item.allowed_actions?.includes(action)
  const blocked =
    mutation.pending ||
    (mutation.error instanceof MemoryError &&
      ['outcome_unknown', 'revision_conflict', 'policy_changed'].includes(mutation.error.code))
  const write = (operation: string, fields: object) => {
    if (!allowed(operation) || !caps.fence) return
    void mutation
      .run({
        method: 'PATCH',
        path: `/items/${encodeURIComponent(item.id)}`,
        key: crypto.randomUUID(),
        revision: item.revision,
        fence: caps.fence,
        body: { operation, expected_revision: item.revision, ...fields },
      })
      .then((reply) => {
        const result = reply?.data as { item?: Detail['item'] } | undefined
        if (result?.item?.id) {
          if (result.item.id !== item.id) open(result.item.id)
          else setCurrent(result.item)
        }
      })
  }
  const tags = Array.isArray(item.tags) ? item.tags : []
  return (
    <>
      <div className="ui-inline ui-detail-kind"><KindTile kind={item.kind} /><span className="ui-kicker">{kindOf(item.kind).label} · {item.scope.type === 'global_user' ? 'every project' : item.scope.id}</span></div>
      <h3 className="ui-detail-title">{item.title}</h3>
      <div className="ui-detail-content">{item.content}</div>
      {item.summary && item.summary !== item.content && <p className="ui-muted">{item.summary}</p>}
      <div className="ui-facts-grid">
        <div><span>Confidence</span><Pill tone={confidenceTone(item.confidence)}>{confidenceWord(item.confidence)}</Pill></div>
        <div><span>Sensitivity</span><Pill tone={item.sensitivity === 'normal' ? 'off' : 'warn'}>{confidenceWord(item.sensitivity)}</Pill></div>
        <div><span>Status</span>{item.status}{item.pinned ? ' · pinned' : ''}</div>
        <div><span>Changed</span><When at={item.updated_at} /></div>
        <div><span>Freshness</span>{item.staleness_flag ? item.staleness_flag.replaceAll('_', ' ') : 'Not checked yet'}</div>
        <div><span>Trust</span>{item.trust_tier ?? 'not reported'}</div>
        <div className="ui-span2"><span>Applies to</span><ApplicabilityLabel item={item} /></div>
        <div className="ui-span2"><span>Valid</span>from {item.valid_from ? <When at={item.valid_from} /> : 'unknown'} · recorded <When at={item.recorded_from ?? item.created_at} /></div>
      </div>
      {tags.length > 0 && <div className="ui-chips ui-tags">{tags.map((t) => <span key={t} className="ui-chip">#{t}</span>)}</div>}
      {immutable && <div className="ui-strip warn">Older version — read only. Open the current one to edit.</div>}
      {item.superseded_by_id && <button type="button" className="st-btn sm" onClick={() => open(item.superseded_by_id!)}>Open the current version</button>}
      <div className="ui-detail-actions">
        <button type="button" className="st-btn sm"
          disabled={!allowed('edit') || blocked}
          onClick={() => {
            if (!editing) mutation.clear()
            setEditing((v) => !v)
          }}
        >
          <EditIcon size={13} />Edit memory
        </button>
        <button type="button" className="st-btn sm" disabled={!allowed('pin') || blocked} onClick={() => write('pin', { pinned: !item.pinned })}>
          <PinIcon size={13} />{item.pinned ? 'Unpin' : 'Pin'}
        </button>
        <button type="button" className="st-btn sm" disabled={!allowed('archive') || blocked} onClick={() => setConfirm('archive')}>
          <ArchiveIcon size={13} />Archive
        </button>
        <button type="button" className="st-btn sm" disabled={!allowed('delete') || blocked} onClick={() => setConfirm('delete')}>
          Remove from recall
        </button>
        {['archived', 'deleted'].includes(item.status) && (
          <button type="button" className="st-btn sm" disabled={!allowed('restore') || blocked} onClick={() => write('restore', { status: 'active' })}>
            Restore to current recall
          </button>
        )}
        <button type="button" className="st-btn sm ghost" disabled={!supports(caps, 'GET', '/items/{item_id}/history')} onClick={() => setHistory((v) => !v)}>
          View history
        </button>
        <button type="button" className="st-btn sm ghost"
          onClick={() => {
            if (!editing) {
              refresh()
              return
            }
            setComparisonError(undefined)
            comparing.current?.abort()
            const controller = new AbortController()
            comparing.current = controller
            void client.currentDetail(item.id, controller.signal).then(
              (value) => {
                if (!controller.signal.aborted) setComparison(value)
              },
              (error) => {
                if (!controller.signal.aborted) setComparisonError(error)
              },
            )
          }}
        >
          Reload current version
        </button>
        <button type="button" className="st-btn sm ghost" onClick={yourData}>Permanent erasure — Your data</button>
      </div>
      {confirm && (
        <section aria-label="Confirm memory action" className="ui-strip warn ui-confirm">
          <h3>{confirm === 'archive' ? 'Archive this version?' : 'Remove this version from ordinary recall?'}</h3>
          <p>This is not permanent erasure. Authorized history is retained.</p>
          <button
            autoFocus
            className="st-btn sm primary"
            disabled={blocked}
            onClick={() => {
              write(confirm, { status: confirm === 'archive' ? 'archived' : 'deleted' })
              setConfirm(undefined)
            }}
          >
            Confirm {confirm}
          </button>
          <button className="st-btn sm ghost" onClick={() => setConfirm(undefined)}>Cancel</button>
        </section>
      )}
      <MutationStatus mutation={mutation} client={client} />
      <h4 className="ui-kicker ui-detail-h">Where it came from</h4>
      <Evidence sources={detail.sources} reviews={detail.reviews} />
      {detail.related_items?.length ? (
        <>
          <h4 className="ui-kicker ui-detail-h">Related memories</h4>
          <div className="ui-chips">
            {detail.related_items.map((related) => (
              <button type="button" key={related.id} className="ui-chip" onClick={() => open(related.id)}>{related.title}</button>
            ))}
          </div>
        </>
      ) : null}
      {!immutable && !allowed('edit') && (
        <p className="ui-muted ui-small">This memory service does not allow editing this memory from here.</p>
      )}
      {editing && (
        <form
          className="st-form ui-edit"
          onSubmit={(e) => {
            e.preventDefault()
            write('edit', {
              ...draft,
              tags: draft.tags
                .split(',')
                .map((t) => t.trim())
                .filter(Boolean),
            })
          }}
        >
          <h4 className="ui-kicker">Edit draft</h4>
          {(['title', 'content', 'summary', 'tags'] as const).map((field) => (
            <label key={field} className="st-field-wide">
              {field}
              <textarea
                required={field === 'title' || field === 'content'}
                value={draft[field]}
                onChange={(e) => setDraft({ ...draft, [field]: e.target.value })}
              />
            </label>
          ))}
          <label className="ui-filter">
            Confidence
            <select value={draft.confidence} onChange={(e) => setDraft({ ...draft, confidence: e.target.value })}>
              {confidences.map((v) => (
                <option key={v}>{v}</option>
              ))}
            </select>
          </label>
          <label className="ui-filter">
            Sensitivity
            <select value={draft.sensitivity} onChange={(e) => setDraft({ ...draft, sensitivity: e.target.value })}>
              {sensitivities.map((v) => (
                <option key={v}>{v}</option>
              ))}
            </select>
          </label>
          <button className="st-btn primary sm" disabled={blocked || Boolean(mutation.reply)} type="submit">
            Save edit
          </button>
          <button type="button" className="st-btn ghost sm" onClick={() => setEditing(false)}>
            Keep draft and close editor
          </button>
          {mutation.error instanceof MemoryError && mutation.error.code === 'revision_conflict' && (
            <p>
              Your unsaved draft is retained above. Reload the current authorized version to compare it with your draft;
              no edit was overwritten.
            </p>
          )}
        </form>
      )}
      {comparisonError !== undefined && <Failure error={comparisonError} />}
      {comparison && (
        <section aria-label="Compare current version">
          <h3>Current authorized version</h3>
          <p>{comparison.item.title}</p>
          <div className="memory-content">{comparison.item.content}</div>
          <p>Your draft above is unchanged. Review both before explicitly saving again.</p>
          <button
            onClick={() => {
              setCurrent(comparison.item)
              setComparison(undefined)
              mutation.clear()
            }}
          >
            Use this revision for reviewed draft
          </button>
          <button onClick={() => setComparison(undefined)}>Keep comparing later</button>
        </section>
      )}
      {!immutable && <ScopePromotion client={client} caps={caps} item={item} invalidate={invalidate} saved={saved} />}
      {history && <History client={client} id={item.id} open={open} />}
    </>
  )
}

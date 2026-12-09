import { useEffect, useRef, useState } from 'react'
import { QualityIcon } from '../../icons'
import { Pill } from '../../kit'
import { Meter } from '../../ui/charts'
import { wordDiff } from '../../ui/diff'
import { Kbd, KindTile, When, kindOf, useToast } from '../../ui/parts'
import { verdictTone } from './Review'
import { MemoryError } from '../client'
import { ApplicabilityLabel } from '../library/Library'
import { MutationStatus, useMutation } from '../mutation'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
import type { Item } from '../types'
import { canDecide, candidateDetail, ownerReason, terminal, sameApplicability } from './client'
import { Evidence } from './Evidence'
import type { CandidateDetail } from './types'
import { useReview } from './useReview'
const UNDO_MS = 8000
const ACTION_WORDS: Record<string, { label: string; doing: string; done: string; key: string }> = {
  promote: { label: 'Keep', doing: 'Keeping', done: 'Kept', key: 'K' },
  merge: { label: 'Merge into existing', doing: 'Merging', done: 'Merged', key: 'M' },
  defer: { label: 'Later', doing: 'Putting off', done: 'Put off', key: 'L' },
  reject: { label: 'Reject', doing: 'Rejecting', done: 'Rejected', key: 'R' },
}

export function CandidateReview(
  props: PanelProps & { id: string; back: () => void; onStatus: (id: string, status: string) => void; active?: boolean; onDecided?: () => void },
) {
  const result = useResource(props.id, (signal) => candidateDetail(props.client, props.id, signal))
  return (
    <section
      aria-label="Candidate review"
      className="st-card ui-detail ui-review"
      tabIndex={-1}
      onKeyDown={(event) => {
        if (event.key === 'Escape') {
          event.stopPropagation()
          props.back()
        }
      }}
    >
      <div className="ui-detail-top">
        <span className="ui-kicker">Candidate</span>
        <button type="button" className="st-btn ghost sm" onClick={props.back}>Back to review queue</button>
      </div>
      {result.loading && <p role="status" className="ui-muted">Loading candidate evidence…</p>}
      {result.error !== undefined && <Failure error={result.error} retry={result.refresh} />}
      {result.data && <Editor {...props} initial={result.data} />}
    </section>
  )
}
function Editor({
  initial,
  client,
  caps,
  openItem,
  id,
  onStatus,
  active = false,
  onDecided,
}: PanelProps & { initial: CandidateDetail; id: string; onStatus: (id: string, status: string) => void; active?: boolean; onDecided?: () => void }) {
  const review = useReview(initial, (signal) => candidateDetail(client, id, signal))
  const [target, setTarget] = useState('')
  const [mergeTarget, setMergeTarget] = useState<Item>()
  const [mergeError, setMergeError] = useState<unknown>()
  const [confirm, setConfirm] = useState<string>()
  const [override, setOverride] = useState(false)
  const [staged, setStaged] = useState<string>()
  const timer = useRef<number>(undefined)
  const toast = useToast()
  const mutation = useMutation(client, review.deny, () => {
    setConfirm(undefined)
    void review.reload(true)
  })
  const c = review.current.candidate
  useEffect(() => onStatus(id, staged ? `${ACTION_WORDS[staged].doing.toLowerCase()}` : c.status), [id, c.status, onStatus, staged])
  useEffect(() => () => window.clearTimeout(timer.current), [])
  const score = c.metadata?.distill_quality_judge?.score
  const lowQuality = c.judge_verdict === 'reject' || (typeof score === 'number' && score < 0.5)
  const uncertain = mutation.error instanceof MemoryError && mutation.error.code === 'outcome_unknown'
  const blocked = mutation.pending || review.loading || Boolean(mutation.error) || Boolean(mutation.reply) || Boolean(staged)
  const allowed = (action: string) =>
    canDecide(caps, c, 'candidates', action) &&
    !terminal(c) &&
    (!(action === 'promote' || action === 'merge') ||
      (c.sensitivity !== 'secret_prohibited' && review.current.sources.length > 0))
  const ready = (action: string) =>
    allowed(action) && !blocked &&
    !(action === 'merge' && (!mergeTarget || mergeTarget.revision === undefined || !sameApplicability(c, mergeTarget))) &&
    !(action === 'promote' && lowQuality && !override)
  const decide = (action: string) => {
    if (!allowed(action) || !caps.fence) return
    if (action === 'merge' && (!mergeTarget || mergeTarget.revision === undefined || !sameApplicability(c, mergeTarget))) return
    void mutation.run({
      method: 'POST',
      path: `/candidates/${encodeURIComponent(id)}/${action}`,
      key: crypto.randomUUID(),
      revision: c.revision,
      fence: caps.fence,
      // TrickTic's review takes exactly the current revision and, for a merge,
      // the target's id and revision. It keeps no decision notes, and the
      // low-quality override is a confirmation on this page only.
      body: {
        expected_revision: c.revision,
        ...(action === 'merge' ? { merge_target: { id: mergeTarget!.id, revision: mergeTarget!.revision } } : {}),
      },
    }).then((reply) => {
      if (reply) toast({ text: <>{ACTION_WORDS[action].done} “{c.title}”</> }, 3000)
    })
  }
  /** A decision waits out its Undo before it is sent; Undo means it was never sent. */
  const stage = (action: string) => {
    if (!ready(action)) return
    setConfirm(undefined)
    setStaged(action)
    const words = ACTION_WORDS[action]
    timer.current = window.setTimeout(() => {
      setStaged(undefined)
      decide(action)
    }, UNDO_MS)
    toast({ text: <>{words.doing} “{c.title}”</>, undo: () => { window.clearTimeout(timer.current); setStaged(undefined) } }, UNDO_MS)
    onDecided?.()
  }
  const stageRef = useRef(stage)
  stageRef.current = stage
  useEffect(() => {
    if (!active) return
    const key = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.ctrlKey || event.metaKey || event.altKey) return
      if (event.target instanceof Element && event.target.closest('input, textarea, select, [contenteditable="true"]')) return
      if (document.querySelector('[role="dialog"]')) return
      const action = Object.keys(ACTION_WORDS).find((a) => ACTION_WORDS[a].key.toLowerCase() === event.key.toLowerCase())
      if (!action) return
      event.preventDefault()
      if (action === 'promote' && lowQuality && !override) setConfirm('promote')
      else stageRef.current(action)
    }
    window.addEventListener('keydown', key)
    return () => window.removeEventListener('keydown', key)
  }, [active, lowQuality, override])
  if (review.denied)
    return <p role="alert" className="ui-strip bad">Access to this candidate changed. Its evidence and your draft were cleared. Reload to continue.</p>
  const original = review.current.original?.item
  const changes = Boolean(original || review.current.conflicts?.length)
  const judge = typeof score === 'number' ? Math.max(0, Math.min(1, score)) : undefined
  return (
    <>
      <div className="ui-inline ui-detail-kind">
        <KindTile kind={c.kind} />
        <span className="ui-kicker">New {kindOf(c.kind).label.toLowerCase()} · <When at={c.created_at} /></span>
        <span className="ui-flex-space" />
        {changes && <Pill tone="warn">Changes an existing memory</Pill>}
        {staged && <Pill tone="info">{ACTION_WORDS[staged].doing}…</Pill>}
      </div>
      <h3 className="ui-detail-title">{c.title}</h3>
      {original ? (
        <div className="ui-grid ui-cols-2 ui-compare">
          <div className="ui-well"><div className="ui-kicker">In memory now</div><DiffText before={original.content} after={c.content} side="before" /></div>
          <div className="ui-well ui-well-new"><div className="ui-kicker">This would say</div><DiffText before={original.content} after={c.content} side="after" /></div>
        </div>
      ) : (
        <div className="ui-detail-content">{c.content}</div>
      )}
      {original && (
        <button type="button" className="st-btn sm ghost" data-memory-id={original.id} onClick={() => openItem(original.id)}>Open original and history</button>
      )}
      {review.current.conflicts?.map((conflict) => (
        <div key={conflict.item_id} className="ui-strip warn">
          <span className="ui-strip-words">Conflicts with an existing memory: {conflict.reason}</span>
          <button type="button" className="st-btn sm" data-memory-id={conflict.item_id} onClick={() => openItem(conflict.item_id)}>
            Inspect conflicting memory {conflict.title ?? conflict.item_id}
          </button>
        </div>
      ))}
      <div className={`ui-judge ${verdictTone(c.judge_verdict)}`}>
        <span className="ui-need-icon" aria-hidden="true"><QualityIcon /></span>
        <div className="ui-item-main">
          <b>{c.judge_verdict ? `The judge says ${c.judge_verdict}` : 'Not judged yet'}{judge !== undefined && ` · ${judge.toFixed(2)}`}</b>
          <span className="ui-muted ui-small">{c.judge_rationale ?? 'No reason given.'}</span>
        </div>
        {judge !== undefined && (
          <div className="ui-judge-meter"><Meter value={judge} color={`var(--${judge >= 0.7 ? 'success' : judge >= 0.4 ? 'warn' : 'danger'})`} label={`Judge score ${judge.toFixed(2)}`} />
            <span className="ui-faint"><span>reject</span><span>keep</span></span></div>
        )}
      </div>
      <div className="ui-facts-grid">
        <div><span>Why it is here</span>{c.review_reason ?? 'No reason given'}</div>
        <div><span>Confidence · sensitivity</span>{c.confidence} · {c.sensitivity}</div>
        <div className="ui-span2"><span>Applies to</span><ApplicabilityLabel item={c as Item} /></div>
        <div className="ui-span2 ui-faint ui-small">Candidate {c.id} · revision {c.revision ?? 'unavailable'} · trust {c.trust_tier ?? 'not reported'}</div>
      </div>
      {ownerReason(c) && <div className="ui-strip warn">Owner required: {ownerReason(c)}. An agent request cannot decide this.</div>}
      {terminal(c) && (
        <div className="ui-strip">Decided: {c.metadata?.queue_disposition?.reason ?? c.review_reason ?? c.status}. Kept for history; nothing to decide.</div>
      )}
      {review.current.promoted_item_id && (
        <button type="button" className="st-btn sm" data-memory-id={review.current.promoted_item_id} onClick={() => openItem(review.current.promoted_item_id!)}>
          Open accepted memory and scope preview
        </button>
      )}
      {!terminal(c) && (
        <>
          {lowQuality && (
            <label className="ui-check">
              <input type="checkbox" checked={override} onChange={(e) => setOverride(e.target.checked)} />
              Deliberately override low quality after reviewing the rationale
            </label>
          )}
          <div className="ui-decide">
            {(['promote', 'merge', 'defer', 'reject'] as const).map((action) => (
              <button key={action} type="button" className={`st-btn${action === 'promote' ? ' primary' : action === 'reject' ? ' danger' : ''}`}
                disabled={!ready(action)} aria-keyshortcuts={ACTION_WORDS[action].key}
                onClick={() => (action === 'merge' && !mergeTarget ? undefined : stage(action))}>
                {ACTION_WORDS[action].label}<Kbd>{ACTION_WORDS[action].key}</Kbd>
              </button>
            ))}
          </div>
          <p className="ui-faint ui-small">Each decision waits {UNDO_MS / 1000} seconds with Undo before it is sent. Keeping leaves its scope as it is; making it apply to every project is a separate step on the kept memory.</p>
          {!allowed('promote') && (
            <p className="ui-muted ui-small">Keeping is not possible here: it needs a source, a reviewable status, its current revision and the service's permission. Secret content is never kept.</p>
          )}
          <details className="ui-more">
            <summary>Merge into another memory…</summary>
            <div className="ui-chips">
              <label className="ui-filter"><span>Merge target memory ID</span>
                <input value={target} onChange={(e) => { setTarget(e.target.value); setMergeTarget(undefined) }} /></label>
              <MergePreview client={client} target={target} onResult={setMergeTarget} onError={setMergeError} />
            </div>
            {mergeError !== undefined && <Failure error={mergeError} />}
            {mergeTarget && (
              <div className="ui-well">
                <div className="ui-kicker">Merge target</div>
                <p className="ui-small"><ApplicabilityLabel item={mergeTarget} /></p>
                {!sameApplicability(c, mergeTarget) && (
                  <p className="ui-small">Merging is not possible: the two apply to different places. Make the kept memory apply more widely first.</p>
                )}
                <div className="ui-detail-content">{mergeTarget.content}</div>
                <p className="ui-faint ui-small">Revision {mergeTarget.revision ?? 'unavailable'}. Sources and history are kept.</p>
              </div>
            )}
          </details>
        </>
      )}
      <h4 className="ui-kicker ui-detail-h">Where it came from</h4>
      <Evidence sources={review.current.sources} reviews={review.current.reviews} />
      {confirm && (
        <section className="ui-strip warn ui-confirm" aria-label="Confirm candidate decision"
          onKeyDown={(event) => { if (event.key === 'Escape') { event.stopPropagation(); setConfirm(undefined) } }}>
          <h4>Keep it anyway?</h4>
          <p className="ui-small">The judge marked “{c.title}” as low quality. Tick the override above, then keep it.</p>
          <div className="ui-inline">
            <button type="button" className="st-btn sm primary" disabled={!override || blocked} onClick={() => stage('promote')}>Confirm promote</button>
            <button type="button" className="st-btn sm ghost" onClick={() => setConfirm(undefined)}>Cancel decision</button>
          </div>
        </section>
      )}
      <MutationStatus mutation={mutation} client={client} />
      <div className="ui-inline">
        <button type="button" className="st-btn sm ghost" disabled={mutation.pending || uncertain || review.loading} onClick={() => void review.reload()}>
          Reload candidate for comparison
        </button>
      </div>
      {review.loading && <p role="status" className="ui-muted">Checking current candidate…</p>}
      {review.error !== undefined && <Failure error={review.error} retry={() => void review.reload()} />}
      {review.comparison && (
        <section aria-label="Compare candidate revision" className="ui-well">
          <h4 className="ui-kicker">Current proposal</h4>
          <div className="ui-detail-content">{review.comparison.candidate.content}</div>
          <p className="ui-small">Status {review.comparison.candidate.status} · {review.comparison.candidate.review_reason ?? 'No reason supplied'}. Review before deciding again.</p>
          <Evidence sources={review.comparison.sources} reviews={review.comparison.reviews} />
          <button type="button" className="st-btn sm"
            onClick={() => { review.accept(); mutation.clear(); setConfirm(undefined); setOverride(false); setMergeTarget(undefined) }}>
            Use reviewed candidate revision
          </button>
        </section>
      )}
    </>
  )
}

/** One side of a word diff: removed words on the old side, added words on the new. */
function DiffText({ before, after, side }: { before: string; after: string; side: 'before' | 'after' }) {
  const parts = wordDiff(before, after)
  return (
    <div className="ui-detail-content">
      {parts.map((p, i) =>
        p.kind === 'same' ? <span key={i}>{p.text}</span>
          : p.kind === 'removed' ? (side === 'before' ? <del key={i} className="ui-diff-old">{p.text}</del> : null)
          : side === 'after' ? <ins key={i} className="ui-diff-new">{p.text}</ins> : null,
      )}
    </div>
  )
}
function MergePreview({
  client,
  target,
  onResult,
  onError,
}: {
  client: PanelProps['client']
  target: string
  onResult: (item: Item) => void
  onError: (error: unknown) => void
}) {
  const [requested, setRequested] = useState('')
  const result = useResource(requested, async (signal) =>
    requested ? client.currentDetail(requested, signal) : undefined,
  )
  return (
    <>
      <button
        type="button"
        className="st-btn sm"
        disabled={!target || result.loading}
        onClick={() => {
          setRequested(target)
          result.refresh()
        }}
      >
        Load merge target
      </button>
      {result.data && result.data.item.id === target && (
        <button
          type="button"
          className="st-btn sm primary"
          onClick={() => {
            onError(undefined)
            onResult(result.data!.item)
          }}
        >
          Use this merge target
        </button>
      )}
      {result.error !== undefined && <Failure error={result.error} retry={result.refresh} />}
    </>
  )
}

import { useCallback, useEffect, useState } from 'react'
import { CheckIcon, RefreshIcon, ReviewIcon } from '../../icons'
import { ConfirmDialog, PageHeader, Pill } from '../../kit'
import { publishBadges } from '../../ui/badges'
import { Meter } from '../../ui/charts'
import { Kbd, KindTile, Tabs, When, useToast } from '../../ui/parts'
import { MemoryError, supports } from '../client'
import { Failure, useResource } from '../resource'
import type { PanelProps } from '../registry'
import { candidateStates, approvalStates, canDecide, reviewList, terminal } from './client'
import { CandidateReview } from './CandidateReview'
import { ApprovalReview } from './ApprovalReview'
import type { Approval, Candidate } from './types'

export const verdictTone = (v?: string | null) => (v === 'keep' ? 'ok' : v === 'reject' ? 'bad' : v ? 'warn' : 'off')
export const verdictWord = (v?: string | null) => (v ? `Judge: ${v}` : 'Not judged')
/** The judge's score when it gave one, as 0–1. */
export const judgeScore = (c: Candidate) => {
  const s = c.metadata?.distill_quality_judge?.score
  return typeof s === 'number' && Number.isFinite(s) ? Math.max(0, Math.min(1, s)) : undefined
}

export function Review(props: PanelProps) {
  const [approvals, setApprovals] = useState(false)
  const [counts, setCounts] = useState<{ candidates?: number; approvals?: number }>({})
  return (
    <section aria-label="Memory review" className="ui-page">
      <PageHeader icon={<ReviewIcon />} tone="work" title="Review">
        {counts.candidates != null ? `${counts.candidates} waiting` : 'New memories wait here until you keep them.'}
        {' · '}Nothing is kept without a decision; sources and history stay attached.
      </PageHeader>
      <Tabs label="Review" value={approvals ? 'approvals' : 'candidates'} onChange={(id) => setApprovals(id === 'approvals')}
        tabs={[{ id: 'candidates', label: 'New memories', count: counts.candidates }, { id: 'approvals', label: 'Agent requests', count: counts.approvals }]} />
      <div hidden={approvals}>
        <Queue {...props} approvals={false} active={!approvals} onCount={(n) => setCounts((c) => ({ ...c, candidates: n }))} />
      </div>
      <div hidden={!approvals}>
        <Queue {...props} approvals active={approvals} onCount={(n) => setCounts((c) => ({ ...c, approvals: n }))} />
      </div>
    </section>
  )
}

function Queue({ approvals, active = true, onCount, ...props }: PanelProps & { approvals: boolean; active?: boolean; onCount: (n?: number) => void }) {
  const { client, caps } = props
  const [status, setStatus] = useState('pending')
  const [query, setQuery] = useState('')
  const [page, setPage] = useState<{ cursor?: string; offset: number }>({ offset: 0 })
  const [selected, setSelected] = useState<string>()
  const [visited, setVisited] = useState<string[]>([])
  const [statuses, setStatuses] = useState<Record<string, string>>({})
  const [decided, setDecided] = useState(0)
  const [bulk, setBulk] = useState<Candidate[]>()
  const [bulkBusy, setBulkBusy] = useState(false)
  const toast = useToast()
  const onStatus = useCallback(
    (id: string, status: string) => setStatuses((previous) => (previous[id] === status ? previous : { ...previous, [id]: status })),
    [],
  )
  const supported = supports(caps, 'GET', approvals ? '/review-requests' : '/candidates')
  const result = useResource(
    JSON.stringify([active, supported, status, query, page]),
    (signal) => (active && supported ? reviewList(client, approvals, status, query, page.cursor, page.offset, signal) : Promise.resolve({ items: [] })),
    250,
  )
  const rows = result.data?.items ?? []
  const total = result.data?.total
  useEffect(() => {
    if (status !== 'pending' || query || !result.data) return
    onCount(total ?? rows.length)
    if (!approvals) publishBadges({ review: total ?? rows.length })
  }, [result.data, status, query, total, rows.length, approvals]) // eslint-disable-line react-hooks/exhaustive-deps
  const select = (id: string, focus = true) => {
    setSelected(id)
    setVisited((previous) => (previous.includes(id) ? previous : [...previous, id]))
    if (focus) requestAnimationFrame(() => document.querySelector<HTMLElement>(`[data-review-editor="${CSS.escape(id)}"] section`)?.focus())
  }
  // The first waiting entry opens by itself, so a decision is one key away.
  useEffect(() => {
    if (active && !selected && rows.length && window.matchMedia?.('(min-width: 1101px)').matches) select(rows[0].id, false)
  }, [active, rows.length]) // eslint-disable-line react-hooks/exhaustive-deps
  const open = rows.filter((r) => !['keeping', 'rejecting', 'deferring', 'merging', 'promoted', 'rejected', 'deferred', 'merged'].includes(statuses[r.id] ?? ''))
  const next = (after?: string) => {
    const index = rows.findIndex((r) => r.id === after)
    const candidate = rows.slice(index + 1).find((r) => open.includes(r)) ?? open.find((r) => r.id !== after)
    if (candidate) select(candidate.id)
    else setSelected(undefined)
  }
  const back = () => {
    const id = selected
    setSelected(undefined)
    requestAnimationFrame(() => document.querySelector<HTMLElement>(`[data-review-id="${CSS.escape(id ?? '')}"]`)?.focus())
  }
  // J and K move through the queue from anywhere on the page except a text field.
  useEffect(() => {
    if (!active) return
    const key = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.ctrlKey || event.metaKey || event.altKey) return
      if (event.target instanceof Element && event.target.closest('input, textarea, select, [contenteditable="true"]')) return
      if (document.querySelector('[role="dialog"]')) return
      // J and ↓ go to the next entry, ↑ to the one before; K is Keep in the editor.
      const k = event.key.toLowerCase()
      if (k !== 'j' && k !== 'arrowdown' && k !== 'arrowup') return
      if (k !== 'j' && !(event.target instanceof Element && event.target.closest('.ui-queue, .ui-review'))) return
      const index = rows.findIndex((r) => r.id === selected)
      const step = k === 'arrowup' ? -1 : 1
      const target = rows[Math.max(0, Math.min(rows.length - 1, index + step))]
      if (target) { event.preventDefault(); select(target.id) }
    }
    window.addEventListener('keydown', key)
    return () => window.removeEventListener('keydown', key)
  }, [active, rows, selected, approvals]) // eslint-disable-line react-hooks/exhaustive-deps

  const yeses = approvals ? [] : (rows as Candidate[]).filter((c) => c.judge_verdict === 'keep' && !terminal(c) && !statuses[c.id] && canDecide(caps, c, 'candidates', 'promote'))
  const keepAll = async (list: Candidate[]) => {
    if (!caps.fence) return
    setBulkBusy(true)
    let kept = 0
    const failed: string[] = []
    for (const c of list) {
      try {
        await client.request(`/candidates/${encodeURIComponent(c.id)}/promote`, new AbortController().signal, {
          method: 'POST', path: `/candidates/${encodeURIComponent(c.id)}/promote`, key: crypto.randomUUID(), revision: c.revision, fence: caps.fence,
          body: { expected_revision: c.revision },
        })
        kept++
        onStatus(c.id, 'promoted')
      } catch {
        failed.push(c.title)
      }
    }
    setBulkBusy(false)
    setBulk(undefined)
    setDecided((d) => d + kept)
    toast({ text: failed.length ? `Kept ${kept}; ${failed.length} could not be kept and stay in the queue.` : `Kept ${kept} memories the judge said yes to.`, tone: failed.length ? 'bad' : 'ok' })
    result.refresh()
  }

  if (!supported)
    return <p className="ui-muted">{approvals ? 'Agent requests are' : 'Review is'} not offered by this memory service for this sign-in.</p>
  const shown = total ?? rows.length
  return (
    <div className="ui-page">
      <div className="ui-chips ui-review-bar">
        <label className="ui-filter">
          <span>Review status</span>
          <select value={status} onChange={(e) => { setStatus(e.target.value); setPage({ offset: 0 }); setSelected(undefined) }}>
            {(approvals ? approvalStates : candidateStates).map((s) => <option key={s} value={s}>{s}</option>)}
          </select>
        </label>
        <label className="ui-filter">
          <span>Search this page of the queue</span>
          <input value={query} onChange={(e) => { setQuery(e.target.value); setPage({ offset: 0 }) }} />
        </label>
        <button type="button" className="st-btn sm ghost" onClick={() => { setStatuses({}); result.refresh() }}><RefreshIcon size={13} />Refresh queue</button>
        {(query || status !== 'pending') && (
          <button type="button" className="st-btn sm ghost" onClick={() => { setStatus('pending'); setQuery(''); setPage({ offset: 0 }) }}>Clear review filters</button>
        )}
        <span className="ui-flex-space" />
        {!approvals && yeses.length > 0 && (
          <button type="button" className="st-btn primary" disabled={bulkBusy} onClick={() => setBulk(yeses)}>
            <CheckIcon size={14} />Keep the judge’s {yeses.length} {yeses.length === 1 ? 'yes' : 'yeses'}
          </button>
        )}
      </div>
      {status === 'pending' && !approvals && shown > 0 && (
        <div className="ui-progress-line" aria-label={`${decided} decided this visit, ${shown} still waiting`}>
          <Meter value={decided / Math.max(1, decided + shown)} label="Decided this visit" color="linear-gradient(90deg, var(--accent), var(--series-7))" />
          <span className="ui-faint ui-small">{decided} decided this visit · {shown} waiting</span>
        </div>
      )}
      {result.loading && !result.data && <p role="status" className="ui-muted">Loading review queue…</p>}
      {result.error !== undefined && <Failure error={result.error} retry={result.refresh} />}
      {result.error instanceof MemoryError && result.error.code === 'cursor_expired' && (
        <button type="button" className="st-btn sm" onClick={() => setPage({ offset: 0 })}>Restart queue with these filters</button>
      )}
      {result.data && (
        <div className={selected ? 'ui-grid ui-split-left' : undefined}>
          <section className="st-card ui-list ui-queue" aria-label={approvals ? 'Agent requests' : 'Review queue'} hidden={Boolean(selected) && window.matchMedia?.('(max-width: 1100px)').matches}>
            {!rows.length && (
              <div className="st-empty">
                <strong>{query || status !== 'pending' ? 'Nothing matches' : 'Review is clear'}</strong>
                <span>{query || status !== 'pending' ? 'Clear the filters to return to waiting work.' : 'New memories from your agents appear here.'}</span>
              </div>
            )}
            <ul className="ui-rows">
              {rows.map((row) => {
                const c = row as Candidate
                const a = row as Approval
                const st = statuses[row.id] ?? row.status
                const score = approvals ? undefined : judgeScore(c)
                return (
                  <li key={row.id}>
                    <button type="button" className={`ui-item ui-queue-item${row.id === selected ? ' on' : ''}`} data-review-id={row.id} onClick={() => select(row.id)}
                      aria-current={row.id === selected ? 'true' : undefined}>
                      {!approvals && <KindTile kind={c.kind} />}
                      <span className="ui-item-main">
                        <span className="ui-item-title">{approvals ? a.requesting_agent_label : c.title}</span>
                        <span className="ui-inline ui-queue-meta">
                          {approvals ? <Pill tone="info">{a.candidate_count} memories</Pill> : <Pill tone={verdictTone(c.judge_verdict)}>{verdictWord(c.judge_verdict)}</Pill>}
                          {st !== 'pending' && <Pill tone="off">{st}</Pill>}
                          {score !== undefined && <span className="ui-queue-score"><Meter value={score} color="var(--text-faint)" label={`Judge score ${score.toFixed(2)}`} /></span>}
                          <span className="ui-faint ui-small"><When at={approvals ? a.requested_at : c.created_at} /></span>
                        </span>
                      </span>
                    </button>
                  </li>
                )
              })}
            </ul>
            <div className="ui-pager">
              <span className="ui-faint">{result.data.total === undefined ? `${rows.length} loaded` : `${page.offset + 1}–${page.offset + rows.length} of ${result.data.total}`}</span>
              <button type="button" className="st-btn sm" disabled={!page.offset} onClick={() => setPage({ offset: 0 })}>First review page</button>
              <button type="button" className="st-btn sm"
                disabled={!result.data.next_cursor && !(result.data.total !== undefined && page.offset + rows.length < result.data.total)}
                onClick={() => setPage({ cursor: result.data?.next_cursor ?? undefined, offset: page.offset + rows.length })}>
                Next review page
              </button>
            </div>
            {!approvals && rows.length > 0 && <p className="ui-faint ui-small ui-keys"><Kbd>J</Kbd> next · <Kbd>K</Kbd> keep · <Kbd>R</Kbd> reject · <Kbd>L</Kbd> later</p>}
          </section>
          <div className="ui-editors">
            {/* Visited editors stay mounted: a decision waiting out its Undo, retries and drafts survive moving through the queue. */}
            {visited.map((id) => (
              <div key={id} data-review-editor={id} hidden={selected !== id}>
                {approvals ? (
                  <ApprovalReview {...props} id={id} back={back} onStatus={onStatus} />
                ) : (
                  <CandidateReview {...props} id={id} back={back} onStatus={onStatus} active={selected === id && active}
                    onDecided={() => { setDecided((d) => d + 1); next(id) }} />
                )}
              </div>
            ))}
          </div>
        </div>
      )}
      {bulk && (
        <ConfirmDialog title={`Keep ${bulk.length} ${bulk.length === 1 ? 'memory' : 'memories'}?`} confirmLabel={`Keep ${bulk.length}`} busy={bulkBusy}
          onConfirm={() => void keepAll(bulk)} onCancel={() => setBulk(undefined)}>
          The judge said keep to each of these. They are kept as they are, with their sources and history. Anything the service refuses stays in the queue.
          <ul className="ui-bulk-list">{bulk.slice(0, 8).map((c) => <li key={c.id}>{c.title}</li>)}{bulk.length > 8 && <li>…and {bulk.length - 8} more</li>}</ul>
        </ConfirmDialog>
      )}
    </div>
  )
}

import { useEffect, useRef, useState } from 'react'
import { clearsContent, MemoryError, supports } from '../client'
import type { PanelProps } from '../registry'
import { Failure } from '../resource'
import { useMutation } from '../mutation'
import { validReferenceStatus, validReferencePage, type ReferenceStatus, type ReferencePage } from './references'
export function References({ client, caps }: Pick<PanelProps, 'client' | 'caps'>) {
  const [status, setStatus] = useState<ReferenceStatus>()
  const [page, setPage] = useState<ReferencePage>()
  const [error, setError] = useState<unknown>()
  const [pending, setPending] = useState(false)
  const controller = useRef<AbortController | undefined>(undefined)
  const clear = () => { setStatus(undefined); setPage(undefined) }
  const mutation = useMutation(client, clear)
  useEffect(() => () => controller.current?.abort(), [client])
  const allowed = supports(caps, 'GET', '/references/status') && caps.fence?.mode !== 'off' && caps.scope.capabilities.includes('memory.inspect')
  const load = async () => {
    if (!allowed || pending) return
    const c = new AbortController(); controller.current = c
    setPending(true); setError(undefined); clear(); mutation.clear()
    try {
      const result = (await client.request<ReferenceStatus>('/references/status', c.signal)).data
      if (!validReferenceStatus(result, caps.scope.repository_id ?? undefined)) throw new MemoryError('upstream_invalid_response')
      if (!c.signal.aborted) setStatus(result)
    } catch (e) { if (!c.signal.aborted) { setError(e); if (clearsContent(e)) clear() } }
    finally { if (!c.signal.aborted) setPending(false) }
  }
  const browse = async (next = false) => {
    if (!status?.snapshot_id || pending || !supports(caps, 'GET', '/references/entries')) return
    const c = new AbortController(); controller.current = c
    setPending(true); setError(undefined); setPage(undefined)
    const q = new URLSearchParams({ snapshot_id: status.snapshot_id, snapshot_revision: String(status.snapshot_revision) })
    if (next && page?.next_cursor) q.set('cursor', page.next_cursor)
    try {
      const result = (await client.request<ReferencePage>(`/references/entries?${q}`, c.signal)).data
      if (!validReferencePage(result, status)) throw new MemoryError('upstream_invalid_response')
      if (!c.signal.aborted) setPage(result)
    } catch (e) { if (!c.signal.aborted) { setError(e); if (clearsContent(e)) clear() } }
    finally { if (!c.signal.aborted) setPending(false) }
  }
  const refresh = Boolean(status?.refresh_available && supports(caps, 'POST', '/references/refresh') && caps.fence?.mode === 'learn' && !caps.fence.paused && caps.scope.capabilities.includes('memory.manage_content'))
  return <section aria-label="Repository reference index" className="st-card ui-pad">
    <h3>Repository & board references</h3>
    <p>Inspect source commits and copied reference evidence. Git facts are separate from learned memory and candidate review.</p>
    <button type="button" className="st-btn sm" disabled={!allowed || pending || mutation.pending} onClick={() => void load()}>Inspect reference index</button>
    {!allowed && <p>Reference adapter unavailable or access disabled. Select an authorized project and verify its adapter.</p>}
    {pending && <><p role="status">Loading reference evidence…</p><button type="button" className="st-btn sm" onClick={() => { controller.current?.abort(); setPending(false) }}>Cancel reference request</button></>}
    {error !== undefined && <Failure error={error} retry={() => void load()} />}
    {status && <>
      <ReferenceEvidence status={status} />
      <button type="button" className="st-btn sm" disabled={!refresh || pending || mutation.pending} onClick={() => void mutation.run({ method: 'POST', path: '/references/refresh', body: {}, revision: status.source_revision, key: crypto.randomUUID(), fence: caps.fence! })}>Refresh reference index</button>
      {!refresh && <p>Refresh requires Learn mode, active capture, owner management permission and a configured repository adapter.</p>}
      <button type="button" className="st-btn sm" disabled={!status.snapshot_id || pending || !supports(caps, 'GET', '/references/entries')} onClick={() => void browse()}>Inspect copied references</button>
    </>}
    {mutation.pending && <p role="status">Scheduling reference refresh…</p>}
    {mutation.error !== undefined && <Failure error={mutation.error} />}
    {mutation.error instanceof MemoryError && mutation.error.code === 'outcome_unknown' && <button type="button" className="st-btn sm" onClick={() => void mutation.retry()}>Retry identical refresh request</button>}
    {mutation.reply && <ReferenceRefreshReceipt data={mutation.reply.data} />}
    {page && <section aria-label="Copied reference evidence"><ul>{page.entries.map((r) => <li key={r.id}><strong>{r.title}</strong><p>{r.summary}</p><p>{r.source_kind} · {r.source_ref} · revision {r.source_revision}</p><p>{r.anchor.path}:{r.anchor.line_start}–{r.anchor.line_end} · derived main {r.derived_from_commit}</p><p>Deterministic source summary; contextual data.</p></li>)}</ul>{page.next_cursor && <button type="button" className="st-btn sm" disabled={pending} onClick={() => void browse(true)}>Next reference page</button>}</section>}
  </section>
}
export function ReferenceRefreshReceipt({ data }: { data: unknown }) {
  const state = data && typeof data === 'object' && 'state' in data ? data.state : undefined
  const messages: Record<string, string> = {
    queued: 'Refresh queued. Inspect the index again to check publication; queued work is not a completed snapshot.',
    running: 'Refresh running. Inspect the index again to check publication; running work is not a completed snapshot.',
    succeeded: 'Refresh job succeeded. Inspect the index to verify its published revision and freshness.',
    failed: 'Refresh failed. Inspect the index for available evidence before starting another request.',
    cancelled: 'Refresh cancelled. Inspect the index for available evidence and check the current capture controls.',
  }
  return <p role="status">{typeof state === 'string' && Object.hasOwn(messages, state) ? messages[state] : 'Refresh receipt received; job state is unavailable. Inspect the index for authoritative evidence.'}</p>
}
export function ReferenceEvidence({ status: s }: { status: ReferenceStatus }) {
  return <section aria-label="Reference snapshot provenance">
    <p>Reference freshness: {s.freshness} · indexed {s.indexed_at ?? 'Unavailable'}</p>
    <dl className="memory-operational-facts">
      <dt>Repository</dt><dd>{s.identity?.repository ?? 'Unavailable'}</dd>
      <dt>Main ref</dt><dd>{s.identity?.main_ref ?? 'Unavailable'}</dd>
      <dt>Indexed main commit</dt><dd>{s.indexed_commits?.main ?? 'Unavailable'}</dd>
      <dt>Observed main commit</dt><dd>{s.observed_commits?.main ?? 'Unavailable'}</dd>
      <dt>Board ref</dt><dd>{s.identity?.board_ref ?? 'Unavailable'}</dd>
      <dt>Indexed board commit</dt><dd>{s.indexed_commits?.board ?? 'Unavailable'}</dd>
      <dt>Observed board commit</dt><dd>{s.observed_commits?.board ?? 'Unavailable'}</dd>
    </dl>
    <p>Workspace applicability is unverified. Repository commits do not attest the current checkout, branch or path.</p>
    {s.freshness === 'stale' && <p>Stale source evidence: refresh before relying on this revision.</p>}
    {s.sections.length ? <ul>{s.sections.map((v) => <li key={v.kind}>{v.kind}: {v.status} · {v.row_count} rows · {v.edge_count} edges {v.error && `· ${v.error.replaceAll('_', ' ')}`}</li>)}</ul> : <p>Reference sections unavailable.</p>}
    <ul>{s.coverage.map((v) => <li key={v}>{v.replaceAll('_', ' ')}</li>)}</ul>
    <p>Your data exports and erasure cover memory-owned copies. Original Git and board records remain outside memory erasure.</p>
  </section>
}

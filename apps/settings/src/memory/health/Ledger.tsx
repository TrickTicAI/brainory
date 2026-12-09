import { useState } from 'react'
import { MemoryError, supports } from '../client'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
import { bounded, stamp } from './model'
import { WorkLinks } from './Evidence'
interface Event {
  id?: string
  memory_item_id?: string
  memory_candidate_id?: string
  predecessor_memory_item_id?: string
  injected_at?: string
  created_at?: string
  op?: string
  rank?: number
  purpose?: string
}
/** Existing source routes remain useful even when richer job/activity projections are absent. */
export function Ledger(props: PanelProps) {
  const [writes, setWrites] = useState(false)
  const [cursor, setCursor] = useState('')
  const [run, setRun] = useState('')
  const result = useResource(
    JSON.stringify([writes, cursor, run]),
    async (signal) => {
      const endpoint = writes ? '/write-decisions' : '/injections'
      if (!supports(props.caps, 'GET', endpoint)) throw new MemoryError('coverage_incomplete')
      const query = new URLSearchParams({ limit: '50', include_diagnostics: 'false' })
      if (cursor) query.set('cursor', cursor)
      if (run && !writes) query.set('run_id', run)
      const body = (
        await props.client.request<{
          decisions?: Event[]
          injections?: Event[]
          next_cursor?: string
          snapshot_revision?: string
        }>(`${endpoint}?${query}`, signal)
      ).data
      const rows = writes ? body?.decisions : body?.injections
      if (
        !bounded(body) ||
        !Array.isArray(rows) ||
        rows.length > 50 ||
        !rows.every(
          (r) =>
            r &&
            typeof r === 'object' &&
            (r.memory_item_id === undefined || typeof r.memory_item_id === 'string'),
        )
      )
        throw new MemoryError('upstream_invalid_response')
      return { rows, next: body.next_cursor, snapshot: body.snapshot_revision }
    },
    250,
  )
  return (
    <section aria-label="Delivery and write activity">
      <h3>{writes ? 'Recorded write decisions' : 'Recorded recall deliveries'}</h3>
      <p>
        Delivery shows an item was returned, not that it was used successfully. Write decisions distinguish
        acceptance from unchanged evidence. Purpose missing from an older record stays unverified; no ledger
        row contributes a quality score.
      </p>
      <button
        onClick={() => {
          setWrites((v) => !v)
          setCursor('')
        }}
      >
        {writes ? 'Show delivery activity' : 'Show write activity'}
      </button>
      {!writes && (
        <label>
          Delivery run ID
          <input
            maxLength={128}
            value={run}
            onChange={(e) => {
              setRun(e.target.value)
              setCursor('')
            }}
          />
        </label>
      )}
      <button disabled={result.loading || result.error !== undefined} onClick={result.refresh}>
        Refresh recorded activity
      </button>
      {result.loading && <p role="status">Loading recorded activity…</p>}
      {result.error !== undefined && <Failure error={result.error} retry={result.refresh} />}
      {result.data && (
        <>
          <p>
            Last checked {stamp(result.checked ? new Date(result.checked).toISOString() : null)} ·{' '}
            {result.data.rows.length} records on this page.{' '}
            {result.data.snapshot ? 'Snapshot-bound page.' : 'Snapshot consistency not reported.'}
          </p>
          {result.data.rows.length === 0 && (
            <p>No authorized activity in this page. Empty does not prove health.</p>
          )}
          {result.data.rows.map((row, i) => (
            <article key={row.id ?? i}>
              <h4>
                {writes
                  ? ({
                      add: 'Accepted addition',
                      update: 'Accepted update',
                      supersede: 'Accepted successor',
                      noop: 'Existing evidence retained',
                    }[row.op ?? ''] ?? 'Write outcome unreported')
                  : 'Delivered for recall'}
              </h4>
              <p>
                {stamp(row.created_at ?? row.injected_at)} ·{' '}
                {row.purpose === 'user'
                  ? 'Recorded user purpose; outcome quality unverified'
                  : ['probe', 'internal', 'setup', 'replay'].includes(row.purpose ?? '')
                    ? 'Excluded from user quality'
                    : 'Purpose unverified'}
                {!writes ? ` · recorded rank ${row.rank ?? 'unknown'}` : ''}.
              </p>
              <WorkLinks
                reason={{
                  code: '',
                  component: 'activity',
                  candidate_id: row.memory_candidate_id,
                  item_id: row.memory_item_id,
                }}
                {...props}
              />
              {row.predecessor_memory_item_id && (
                <button onClick={() => props.openItem(row.predecessor_memory_item_id!)}>
                  Open prior evidence
                </button>
              )}
            </article>
          ))}
          {result.data.next ? (
            <button onClick={() => setCursor(result.data!.next!)}>Next recorded activity</button>
          ) : (
            result.data.rows.length === 50 && (
              <p>Latest 50 only; further pagination is not reported by this adapter.</p>
            )
          )}
        </>
      )}
    </section>
  )
}

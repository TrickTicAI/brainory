import { useState } from 'react'
import { MemoryError, supports } from '../client'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
interface Trace {
  id?: string
  run_id?: string
  memory_item_id?: string
  item_title?: string
  source?: string
  rank?: number
  injected_at?: string
  op?: string
  reason?: string
  created_at?: string
  predecessor_memory_item_id?: string
}
export function Traces({ client, caps, openItem }: Pick<PanelProps, 'client' | 'caps' | 'openItem'>) {
  const [writes, setWrites] = useState(false),
    [run, setRun] = useState(''),
    [operation, setOperation] = useState(''),
    [cursor, setCursor] = useState('')
  const result = useResource(
    JSON.stringify([writes, run, operation, cursor]),
    async (signal) => {
      const path = writes ? '/write-decisions' : '/injections'
      if (!supports(caps, 'GET', path)) throw new MemoryError('coverage_incomplete')
      const query = new URLSearchParams({
        limit: '50',
        cursor,
        ...(writes ? { op: operation } : { run_id: run }),
      })
      for (const [key, value] of [...query]) if (!value) query.delete(key)
      const data = (
        await client.request<{ injections?: Trace[]; decisions?: Trace[]; next_cursor?: string }>(
          `${path}?${query}`,
          signal,
        )
      ).data
      const rows = writes ? data.decisions : data.injections
      if (!Array.isArray(rows) || rows.length > 50) throw new MemoryError('upstream_invalid_response')
      return { rows, cursor: data.next_cursor }
    },
    250,
  )
  return (
    <section aria-label="Memory traces" className="st-card ui-pad">
      <h3>Injection / recall traces and write decisions</h3>
      <p>
        Stored delivery and write evidence only. Preview and replay do not create production injection or
        usefulness labels. Retired labels are not interpreted as quality scores.
      </p>
      <button type="button" className="st-btn sm"
        onClick={() => {
          setWrites(!writes)
          setCursor('')
        }}
      >
        {writes ? 'Show injection traces' : 'Show write decisions'}
      </button>
      {writes ? (
        <label>
          Write operation
          <select
            value={operation}
            onChange={(e) => {
              setOperation(e.target.value)
              setCursor('')
            }}
          >
            <option value="">All</option>
            {['add', 'update', 'noop', 'supersede'].map((o) => (
              <option key={o}>{o}</option>
            ))}
          </select>
        </label>
      ) : (
        <label>
          Trace run ID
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
      <button type="button" className="st-btn sm" onClick={result.refresh}>Refresh traces</button>
      {result.loading && <p>Loading traces…</p>}
      {result.error !== undefined && <Failure error={result.error} retry={result.refresh} />}
      {result.data?.rows.map((row, i) => (
        <article key={row.id ?? i}>
          <p>
            {writes ? row.op : row.source} · {row.created_at ?? row.injected_at} · {row.run_id}
          </p>
          <p>
            {row.reason ??
              (writes ? 'Decision explanation unavailable.' : `Stored recall rank: ${row.rank ?? 'unknown'}`)}
          </p>
          {row.memory_item_id && (
            <button type="button" className="st-btn sm" data-memory-id={row.memory_item_id} onClick={() => openItem(row.memory_item_id!)}>
              {row.item_title ?? 'Open evidence and source'}
            </button>
          )}
          {row.predecessor_memory_item_id && (
            <button type="button" className="st-btn sm"
              data-memory-id={row.predecessor_memory_item_id}
              onClick={() => openItem(row.predecessor_memory_item_id!)}
            >
              Open predecessor history
            </button>
          )}
        </article>
      ))}
      {result.data?.rows.length === 0 && (
        <p>No authorized traces match these filters. This does not establish that memory is healthy.</p>
      )}
      {result.data?.cursor ? (
        <button type="button" className="st-btn sm" onClick={() => setCursor(result.data!.cursor!)}>Next traces</button>
      ) : (
        result.data?.rows.length === 50 && (
          <p>Showing the latest 50; this authority does not provide further pagination.</p>
        )
      )}
    </section>
  )
}

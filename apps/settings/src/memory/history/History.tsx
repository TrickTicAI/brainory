import { useState } from 'react'
import type { MemoryClient } from '../client'
import { Failure, useResource } from '../resource'
import { ApplicabilityLabel } from '../library/Library'
export function History({ client, id, open }: { client: MemoryClient; id: string; open: (id: string) => void }) {
  const [page, setPage] = useState(0)
  const [decisions, setDecisions] = useState(0)
  const result = useResource(id, (signal) => client.history(id, signal))
  return (
    <section>
      <h3>Immutable history</h3>
      <p>
        Corrections create successors. Historical text cannot be edited here. Current access and erasure rules apply to
        every version.
      </p>
      {result.loading && <p role="status">Loading history…</p>}
      {result.error !== undefined && <Failure error={result.error} retry={result.refresh} />}
      {result.data && (
        <>
          <ol>
            {result.data.chain.slice(page * 200, (page + 1) * 200).map((item) => (
              <li key={item.id}>
                <button onClick={() => open(item.id)}>
                  {item.title} · {item.status} · {item.created_at}
                </button>
                <p>
                  <ApplicabilityLabel item={item} />
                </p>
                <p>
                  Valid: {item.valid_from ?? 'unavailable'} → {item.valid_to ?? 'open or unavailable'}; recorded:{' '}
                  {item.recorded_from ?? item.created_at} → {item.recorded_to ?? 'open or unavailable'}
                </p>
                <p>
                  Predecessor: {item.predecessor_id ?? 'unavailable'}; successor:{' '}
                  {item.superseded_by_id ?? 'none reported'}
                </p>
              </li>
            ))}
          </ol>
          {result.data.chain.length > 200 && (
            <div className="memory-actions">
              <button disabled={page === 0} onClick={() => setPage(page - 1)}>
                Previous versions
              </button>
              <p>
                Versions {page * 200 + 1}–{Math.min((page + 1) * 200, result.data.chain.length)} of{' '}
                {result.data.chain.length}
              </p>
              <button disabled={(page + 1) * 200 >= result.data.chain.length} onClick={() => setPage(page + 1)}>
                More versions
              </button>
            </div>
          )}
          <h4>Write decisions</h4>
          {result.data.write_decisions.length > 200 && (
            <div className="memory-actions">
              <button disabled={decisions === 0} onClick={() => setDecisions(decisions - 1)}>
                Previous decisions
              </button>
              <p>Decision page {decisions + 1}</p>
              <button
                disabled={(decisions + 1) * 200 >= result.data.write_decisions.length}
                onClick={() => setDecisions(decisions + 1)}
              >
                More decisions
              </button>
            </div>
          )}
          {result.data.write_decisions.length ? (
            <ul>
              {result.data.write_decisions.slice(decisions * 200, (decisions + 1) * 200).map((d) => (
                <li key={d.id}>
                  {d.operation ?? 'Decision'} · {d.reason ?? 'Details unavailable'} ·{' '}
                  {d.created_at ?? 'Time unavailable'}
                </li>
              ))}
            </ul>
          ) : (
            <p>No decision evidence supplied.</p>
          )}
        </>
      )}
    </section>
  )
}

import { useEffect, useRef, useState } from 'react'
import { MemoryClient, MemoryError, clearsContent, type Mutation, type Reply } from './client'
import { Failure } from './resource'
export function useMutation(client: MemoryClient, invalidate: () => void, saved?: () => void) {
  const controller = useRef<AbortController | undefined>(undefined)
  const [state, setState] = useState<{ pending: boolean; error?: unknown; request?: Mutation; reply?: Reply<unknown> }>(
    { pending: false },
  )
  useEffect(() => () => controller.current?.abort(), [client])
  const run = async (request: Mutation) => {
    if (controller.current && !controller.current.signal.aborted) return
    const active = new AbortController()
    controller.current = active
    setState({ pending: true, request })
    try {
      const reply = await client.request(request.path, active.signal, request)
      if (!active.signal.aborted) {
        setState({ pending: false, request, reply })
        saved?.()
      }
      return active.signal.aborted ? undefined : reply
    } catch (error) {
      if (!active.signal.aborted) {
        setState({ pending: false, request, error })
        if (clearsContent(error)) invalidate()
      }
    } finally {
      active.abort()
    }
  }
  return { ...state, run, retry: () => state.request && run(state.request), clear: () => setState({ pending: false }) }
}
export function MutationStatus({
  mutation,
  client,
}: {
  mutation: ReturnType<typeof useMutation>
  client: MemoryClient
}) {
  const [receipt, setReceipt] = useState('')
  const controller = useRef<AbortController | undefined>(undefined)
  useEffect(() => () => controller.current?.abort(), [])
  const error = mutation.error
  const unknown = error instanceof MemoryError && error.code === 'outcome_unknown'
  return (
    <div aria-live="polite">
      {mutation.pending && <p>Saving…</p>}
      {error !== undefined && <Failure error={error} />}
      {unknown && (
        <div className="memory-actions">
          <button onClick={() => void mutation.retry()}>Retry identical request</button>
          {error.requestId && (
            <button
              onClick={() => {
                controller.current?.abort()
                controller.current = new AbortController()
                const active = controller.current
                void client
                  .request<{ status?: string }>(`/receipts/${encodeURIComponent(error.requestId!)}`, active.signal)
                  .then(
                    (reply) => {
                      if (!active.signal.aborted)
                        setReceipt(reply.data.status ?? 'Receipt received. Refresh to inspect the current state.')
                    },
                    () => {
                      if (!active.signal.aborted)
                        setReceipt('Receipt unavailable. Keep the original request for an identical retry.')
                    },
                  )
              }}
            >
              Check receipt
            </button>
          )}
        </div>
      )}
      {receipt && <p>{receipt}</p>}
      {mutation.reply && (
        <p>
          {mutation.reply.status === 202
            ? 'Request saved; enforcement is pending. This is not confirmation of complete protection.'
            : 'Saved. Refresh to inspect the authoritative result.'}
        </p>
      )}
    </div>
  )
}

import { useEffect, useLayoutEffect, useRef, useState } from 'react'
import { MemoryError, clearsContent } from './client'
/** Cancellation plus generation fencing: even a transport ignoring abort cannot publish a late result. */
export function useResource<T>(
  key: string,
  load: (signal: AbortSignal) => Promise<T>,
  delay = 0,
): { data?: T; error?: unknown; loading: boolean; checked?: number; refresh: () => void } {
  const loader = useRef(load)
  useLayoutEffect(() => {
    loader.current = load
  })
  const [generation, refresh] = useState(0)
  const [state, setState] = useState<{
    key: string
    generation: number
    data?: T
    error?: unknown
    loading: boolean
    checked?: number
  }>({ key, generation, loading: true })
  // Install the timer and cancel the previous generation at commit. Waiting for
  // passive effects adds a dense-terminal paint before the debounce even starts.
  // Loading remains asynchronous; the debounce interval is unchanged.
  useLayoutEffect(() => {
    const controller = new AbortController()
    const timer = setTimeout(() => {
      setState({ key, generation, loading: true })
      void loader.current(controller.signal).then(
        (data) => {
          if (!controller.signal.aborted) setState({ key, generation, data, loading: false, checked: Date.now() })
        },
        (error) => {
          if (!controller.signal.aborted) setState({ key, generation, error, loading: false })
        },
      )
    }, delay)
    return () => {
      clearTimeout(timer)
      controller.abort()
    }
  }, [key, generation, delay])
  return {
    ...(state.key === key && state.generation === generation ? state : { loading: true }),
    refresh: () => refresh((n) => n + 1),
  }
}
export function Failure({ error, retry }: { error: unknown; retry?: () => void }) {
  const [{ now, until }, setClock] = useState(() => {
    const now = Date.now()
    return { now, until: now + (error instanceof MemoryError ? error.retryAfter * 1000 : 0) }
  })
  useEffect(() => {
    if (now >= until) return
    const timer = setTimeout(
      () => setClock((clock) => ({ ...clock, now: Date.now() })),
      Math.min(1000, Math.max(0, until - Date.now())),
    )
    return () => clearTimeout(timer)
  }, [now, until])
  // The service answered that it does not offer this. That is a fact about
  // the install, not a failure: no alarm, and nothing to retry.
  if (error instanceof MemoryError && error.code === 'coverage_incomplete')
    return (
      <p role="status" className="memory-unoffered">
        This memory service does not offer this yet. Nothing was changed.
      </p>
    )
  return (
    <div role="alert" className="memory-error">
      <p>{error instanceof MemoryError ? error.message : 'Memory could not be loaded. Retry to reconnect.'}</p>
      {retry && (
        <button disabled={now < until} onClick={retry}>
          {now < until
            ? `Retry in ${Math.ceil((until - now) / 1000)}s`
            : clearsContent(error)
              ? 'Reload authorized view'
              : 'Retry'}
        </button>
      )}
    </div>
  )
}

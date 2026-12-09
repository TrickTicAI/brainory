import { useEffect, useRef, useState } from 'react'
import { clearsContent } from '../client'
/** Reload never discards a decision draft or silently accepts a new revision. */
export function useReview<T>(initial: T, load: (signal: AbortSignal) => Promise<T>) {
  const [current, setCurrent] = useState(initial)
  const [comparison, setComparison] = useState<T>()
  const [error, setError] = useState<unknown>()
  const [loading, setLoading] = useState(false)
  const [denied, setDenied] = useState(false)
  const controller = useRef<AbortController | undefined>(undefined)
  useEffect(() => () => controller.current?.abort(), [])
  const reload = async (afterSave = false) => {
    controller.current?.abort()
    const active = new AbortController()
    controller.current = active
    setLoading(true)
    setError(undefined)
    try {
      const value = await load(active.signal)
      if (!active.signal.aborted) {
        if (afterSave) {
          setCurrent(value)
          setComparison(undefined)
        } else setComparison(value)
      }
    } catch (e) {
      if (!active.signal.aborted) {
        setError(e)
        if (clearsContent(e)) setDenied(true)
      }
    } finally {
      if (!active.signal.aborted) setLoading(false)
    }
  }
  return {
    current,
    comparison,
    error,
    loading,
    denied,
    reload,
    accept: () => {
      if (comparison) setCurrent(comparison)
      setComparison(undefined)
    },
    deny: () => setDenied(true),
  }
}

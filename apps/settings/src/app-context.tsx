import { createContext, useCallback, useContext, useEffect, useRef, useState } from 'react'
import { ApiError, type SettingsApi } from './api/client'

export interface AppServices {
  api: SettingsApi
  /** How often a page asks again while something is in progress (a re-index, projects picking up a change). */
  pollMs: number
  now: () => number
  /** The session ended somewhere else: back to the sign-in page. */
  signedOut: () => void
}

const Context = createContext<AppServices | undefined>(undefined)
export const AppProvider = Context.Provider

export function useApp(): AppServices {
  const value = useContext(Context)
  if (!value) throw new Error('AppProvider is missing')
  return value
}

/** The services when the page has them; memory screens rendered alone (tests, embeds without models) do not. */
export function useOptionalApp(): AppServices | undefined {
  return useContext(Context)
}

export type Loaded<T> = { status: 'loading' } | { status: 'ready'; data: T } | { status: 'error'; error: unknown }

/** Read something from the service. A reload keeps what is on screen until the new answer arrives. */
export function useLoad<T>(load: (app: AppServices) => Promise<T>, key = '') {
  const app = useApp()
  const [state, setState] = useState<Loaded<T>>({ status: 'loading' })
  const [busy, setBusy] = useState(false)
  const [turn, setTurn] = useState(0)
  const loader = useRef(load)
  loader.current = load
  // A reload asked for while a load is in flight waits for its answer, then
  // loads once more. Starting over would throw that answer away, and a page
  // that polls faster than the service answers would never update (EX-250).
  const inFlight = useRef(false)
  const again = useRef(false)
  useEffect(() => {
    let live = true
    inFlight.current = true
    again.current = false
    setBusy(true)
    // Only the load for the current key and page settles; a later one is
    // started here if a reload was asked for meanwhile.
    const settled = () => {
      if (!live) return false
      inFlight.current = false
      if (again.current) setTurn(value => value + 1)
      return true
    }
    loader.current(app).then(
      data => { if (settled()) { setState({ status: 'ready', data }); setBusy(false) } },
      error => {
        if (!settled()) return
        setBusy(false)
        if (error instanceof ApiError && error.code === 'sign_in_required') app.signedOut()
        else setState({ status: 'error', error })
      },
    )
    return () => { live = false }
  }, [app, key, turn])
  const reload = useCallback(() => {
    if (inFlight.current) again.current = true
    else setTurn(value => value + 1)
  }, [])
  const set = useCallback((data: T) => setState({ status: 'ready', data }), [])
  return { state, busy, reload, set }
}

/** Call `tick` every `pollMs` while `active`. */
export function usePoll(active: boolean, tick: () => void) {
  const { pollMs } = useApp()
  const latest = useRef(tick)
  latest.current = tick
  useEffect(() => {
    if (!active) return
    const timer = setInterval(() => latest.current(), pollMs)
    return () => clearInterval(timer)
  }, [active, pollMs])
}

/** Run one change; `error` holds what went wrong until the next try. */
export function useAction() {
  const app = useApp()
  const [busy, setBusy] = useState<string>()
  const [error, setError] = useState<{ what: string; error: unknown }>()
  const run = useCallback(async (what: string, action: () => Promise<void>) => {
    setBusy(what)
    setError(undefined)
    try { await action() } catch (caught) {
      if (caught instanceof ApiError && caught.code === 'sign_in_required') app.signedOut()
      else setError({ what, error: caught })
    } finally { setBusy(undefined) }
  }, [app])
  return { busy, error, run, clear: useCallback(() => setError(undefined), []) }
}

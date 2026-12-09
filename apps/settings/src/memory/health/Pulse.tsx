import { useEffect, useState } from 'react'
import { createPortal } from 'react-dom'
import { MemoryIcon } from '../../icons'
import { MemoryClient, MemoryError, supports } from '../client'
import { memoryHash } from '../navigation'
import { health, pulseState } from './model'
export interface PulseTarget {
  binding: string
  tenant: string
  expires: number
}
/** One explicitly selected scope, no background content reads or corpus aggregation. */
export function GlobalPulse({ target, open }: { target: PulseTarget; open: () => void }) {
  const [state, setState] = useState<{
    text: string
    expires: number
    issue: boolean
    fingerprint: string
    snooze: number
  }>({
    text: 'Memory health unverified',
    expires: 0,
    issue: false,
    fingerprint: '',
    snooze: 0,
  })
  const [snoozed, setSnoozed] = useState<{
    until: number
    fingerprint: string
  }>()
  const [retryAt, setRetryAt] = useState(0)
  const [generation, setGeneration] = useState(0)
  const [clock, setClock] = useState(Date.now)
  useEffect(() => {
    const timer = setInterval(() => setClock(Date.now()), 1000)
    return () => clearInterval(timer)
  }, [])
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout>,
      stopped = false,
      running = false
    const controller = new AbortController()
    const client = new MemoryClient(target.binding)
    const poll = async () => {
      if (running || stopped || controller.signal.aborted) return
      if (target.expires * 1000 <= Date.now()) {
        setState((s) => ({
          ...s,
          text: 'Memory authorization expired',
          expires: 0,
        }))
        return
      }
      if (document.hidden) {
        timer = setTimeout(() => void poll(), 30000)
        return
      }
      running = true
      let delay = 30000
      try {
        const caps = await client.capabilities(controller.signal)
        if (caps.scope.binding_id !== target.binding || caps.scope.tenant_id !== target.tenant)
          throw new MemoryError('scope_changed', 403)
        if (!supports(caps, 'GET', '/health')) throw new MemoryError('coverage_incomplete')
        const h = await health(client, controller.signal)
        if (!controller.signal.aborted)
          setState({
            text: pulseState(h),
            expires: Math.min(target.expires, caps.expires_at ?? 0) * 1000,
            issue: h.enabled && (h.state !== 'healthy' || pulseState(h) !== 'No active pipeline alarm'),
            fingerprint: JSON.stringify([h.state, h.reasons.map((r) => r.code)]),
            snooze: Math.min(24, Math.max(1, h.alarm?.banner_snooze_hours ?? 1)),
          })
      } catch (error) {
        if (!controller.signal.aborted) {
          stopped = error instanceof MemoryError && [401, 403, 404, 410].includes(error.status)
          delay = Math.max(30000, error instanceof MemoryError ? error.retryAfter * 1000 : 0)
          setRetryAt(Date.now() + delay)
          setState({
            text: stopped ? 'Memory access changed' : 'Memory health unavailable',
            expires: 0,
            issue: true,
            fingerprint: 'unavailable',
            snooze: 1,
          })
        }
      } finally {
        running = false
        if (!stopped && !controller.signal.aborted) timer = setTimeout(() => void poll(), delay)
      }
    }
    void poll()
    return () => {
      controller.abort()
      clearTimeout(timer)
    }
  }, [target, generation])
  const fresh = state.expires > clock
  const muted = snoozed && snoozed.until > clock && snoozed.fingerprint === state.fingerprint
  const slot = document.getElementById('memory-global-pulse-slot')
  if (!slot) return null
  return createPortal(
    <details className="memory-global-pulse">
      {/* The Memory icon with a status dot, like the title bar's other buttons (EX-07). */}
      <summary aria-label={`Memory pulse: ${state.text}`} title={`Memory: ${state.text}`}
        data-pulse={muted ? 'snoozed' : !fresh ? 'unverified' : state.issue ? 'issue' : 'ok'}>
        <MemoryIcon size={15} /><i className="memory-pulse-dot" aria-hidden="true" />
      </summary>
      <aside aria-label="Selected scope memory pulse">
        <p>Selected scope pipeline monitor; not a quality score.</p>
        <button
          title="Selected scope pipeline monitor; not a quality score"
          onClick={() => {
            window.location.hash = memoryHash({
              page: 'health',
              binding: target.binding,
              record: 'activity',
            })
            open()
          }}
        >
          Memory · {state.expires && !fresh ? 'Verification expired' : muted ? 'Warning snoozed' : state.text}
        </button>
        {state.issue && !muted && (
          <button
            aria-label={`Snooze memory warning for ${state.snooze} hours`}
            onClick={() =>
              setSnoozed({
                until: clock + state.snooze * 3600000,
                fingerprint: state.fingerprint,
              })
            }
          >
            Snooze
          </button>
        )}
        {muted && <button onClick={() => setSnoozed(undefined)}>Show warning</button>}
        {!fresh && (
          <button disabled={clock < retryAt} onClick={() => setGeneration((v) => v + 1)}>
            Check memory pulse
          </button>
        )}
      </aside>
    </details>,
    slot,
  )
}

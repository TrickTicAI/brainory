import { Component, createContext, useCallback, useContext, useMemo, useState, type ReactNode } from 'react'
import './entry.css'
import { WindowSheet } from './kit/WindowSheet'
import { GlobalPulse, type PulseTarget } from './health/Pulse'
/** A session's verified memory mode, as the ADE shows it on that session's tab. */
export interface Indicator {
  mode: string
  scope: string
  application: string
  paused: boolean
  expiresAt: number
}
interface EntryContext {
  report: (sessionId: string, value?: Indicator) => void
  clear: () => void
  monitor: (target: PulseTarget) => void
}
const MemoryEntry = createContext<EntryContext | undefined>(undefined)
/**
 * What the memory screens tell their surroundings. In the ADE this module
 * owned the tab indicators and the title-bar pulse; here the site shows the
 * pulse in its own header, and a session's indicator goes to whoever embeds
 * the pages (`onIndicator`), because the tabs are the ADE's.
 */
export function MemoryEntryProvider({
  sessionId,
  onIndicator,
  children,
}: {
  sessionId?: string
  onIndicator?: (sessionId: string, value?: Indicator) => void
  children: ReactNode
}) {
  const [pulse, setPulse] = useState<PulseTarget>()
  const monitor = useCallback(
    (target: PulseTarget) =>
      setPulse((current) =>
        current?.binding === target.binding && current.expires === target.expires ? current : target,
      ),
    [],
  )
  const report = useCallback(
    (session: string, value?: Indicator) => onIndicator?.(session, value),
    [onIndicator],
  )
  const clear = useCallback(() => {
    if (sessionId) onIndicator?.(sessionId, undefined)
    setPulse(undefined)
  }, [sessionId, onIndicator])
  const value = useMemo(() => ({ report, clear, monitor }), [report, clear, monitor])
  return (
    <MemoryEntry.Provider value={value}>
      {children}
      {pulse && <GlobalPulse key={pulse.binding} target={pulse} open={() => {}} />}
    </MemoryEntry.Provider>
  )
}
export const useMemoryIndicators = () => useContext(MemoryEntry)

/** A failed screen or an incompatible response must not take the rest of the site down. */
export class MemoryBoundary extends Component<
  { children: ReactNode; onClose?: () => void; closeLabel?: string; page?: string },
  { failed: boolean }
> {
  state = { failed: false }
  static getDerivedStateFromError() {
    return { failed: true }
  }
  /** Opening another screen leaves the failure behind; the screens themselves stay mounted between pages. */
  componentDidUpdate(previous: { page?: string }) {
    if (this.state.failed && previous.page !== this.props.page) this.setState({ failed: false })
  }
  render() {
    if (this.state.failed)
      return (
        <WindowSheet
          error
          title="Memory hit a problem"
          onRetry={() => this.setState({ failed: false })}
          onClose={this.props.onClose}
          closeLabel={this.props.closeLabel}
        >
          Nothing was changed. Try again, or open another page.
        </WindowSheet>
      )
    return this.props.children
  }
}

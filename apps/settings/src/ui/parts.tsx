/**
 * Small shared parts for the memory screens: kind tiles, tabs, chips, keys,
 * the live dot, toasts with Undo, and the "needs a service update" banner.
 */
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'

/** Memory kinds in plain words, each with a fixed chart colour. */
export const KINDS: Record<string, { label: string; plural: string; series: number; glyph: string }> = {
  semantic: { label: 'Fact', plural: 'Facts', series: 1, glyph: 'M5 4h14v16H5zM9 8h6M9 12h6M9 16h3' },
  procedural: { label: 'How-to', plural: 'How-tos', series: 3, glyph: 'M9 6h11M9 12h11M9 18h11M4 6h.01M4 12h.01M4 18h.01' },
  pointer: { label: 'Pointer', plural: 'Pointers', series: 7, glyph: 'M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1' },
  episodic: { label: 'Handoff', plural: 'Handoffs', series: 2, glyph: 'M4 12h12M12 6l6 6-6 6M20 4v16' },
  note: { label: 'Note', plural: 'Notes', series: 5, glyph: 'M4 4h12l4 4v12H4zM16 4v4h4' },
}
export const kindOf = (kind: string) => KINDS[kind] ?? { label: kind.replaceAll('_', ' '), plural: kind.replaceAll('_', ' '), series: 6, glyph: 'M12 4a8 8 0 1 0 0 16 8 8 0 0 0 0-16z' }

export function KindTile({ kind, size = 26 }: { kind: string; size?: number }) {
  const k = kindOf(kind)
  return (
    <span className="ui-kind" style={{ width: size, height: size, color: `var(--series-${k.series})` }} title={k.label} aria-hidden="true">
      <svg viewBox="0 0 24 24" width={size * 0.55} height={size * 0.55} fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round"><path d={k.glyph} /></svg>
    </span>
  )
}

/** A short glyph tile for anything: a two-letter badge or an icon. */
export function Tile({ children, series = 1, size = 36 }: { children: ReactNode; series?: number; size?: number }) {
  return <span className="ui-kind ui-tile" style={{ width: size, height: size, color: `var(--series-${series})` }} aria-hidden="true">{children}</span>
}

export function Tabs<T extends string>({ label, value, tabs, onChange }: {
  label: string
  value: T
  tabs: readonly { id: T; label: ReactNode; count?: number }[]
  onChange: (id: T) => void
}) {
  const refs = useRef<(HTMLButtonElement | null)[]>([])
  const key = (event: React.KeyboardEvent, index: number) => {
    const step = event.key === 'ArrowRight' ? 1 : event.key === 'ArrowLeft' ? -1 : 0
    if (!step) return
    event.preventDefault()
    const next = (index + step + tabs.length) % tabs.length
    refs.current[next]?.focus()
    onChange(tabs[next].id)
  }
  return (
    <div className="ui-tabs" role="tablist" aria-label={label}>
      {tabs.map((t, i) => (
        <button key={t.id} ref={(el) => { refs.current[i] = el }} type="button" role="tab" aria-selected={t.id === value} tabIndex={t.id === value ? 0 : -1}
          className={t.id === value ? 'on' : ''} onClick={() => onChange(t.id)} onKeyDown={(e) => key(e, i)}>
          {t.label}{t.count != null && <span className="ui-tab-count">{t.count.toLocaleString('en-US')}</span>}
        </button>
      ))}
    </div>
  )
}

export function Chip({ on = false, onClick, children, color, count, label }: {
  on?: boolean
  onClick?: () => void
  children: ReactNode
  color?: string
  count?: number
  label?: string
}) {
  return (
    <button type="button" className={`ui-chip${on ? ' on' : ''}`} aria-pressed={onClick ? on : undefined} onClick={onClick} aria-label={label}>
      {color && <i style={{ background: color }} />}
      {children}
      {count != null && <span className="ui-chip-count">{count.toLocaleString('en-US')}</span>}
    </button>
  )
}

export const Kbd = ({ children }: { children: ReactNode }) => <kbd className="ui-kbd">{children}</kbd>
export const LiveDot = ({ tone = 'ok' }: { tone?: 'ok' | 'warn' | 'info' }) => <span className={`ui-live ${tone}`} aria-hidden="true" />

/** Which card brings a route the service does not answer yet. */
export const PENDING_CARDS = {
  storage: { card: 'EX-63', words: 'The service does not run backups from this page yet; today they run as a script on the server.' },
  data: { card: 'EX-63', words: 'The service cannot export or erase memory from this page yet.' },
  privacy: { card: 'EX-65', words: 'The service cannot read or change capture policy from this page yet.' },
  agents: { card: 'EX-65', words: 'The service does not keep a list of connected computers yet.' },
  promote: { card: 'EX-65', words: 'The service cannot move a memory to every project yet.' },
  deliveries: { card: 'EX-67', words: 'The service does not keep a browsable delivery history yet.' },
  scoreboard: { card: 'EX-67', words: 'The service does not publish these figures yet.' },
  replay: { card: 'EX-67', words: 'The service cannot show a replay in detail yet.' },
} as const
export type PendingKey = keyof typeof PENDING_CARDS

/**
 * A part the service does not answer yet: its outline under one banner that
 * says what is missing and which card adds it. No numbers, no buttons.
 */
export function NeedsUpdate({ part, children }: { part: PendingKey; children?: ReactNode }) {
  const p = PENDING_CARDS[part]
  return (
    <section className="ui-pending" aria-label="Needs a memory service update">
      <div className="ui-pending-banner" role="status">
        <span className="ui-pending-icon" aria-hidden="true">
          <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round"><circle cx="12" cy="12" r="8.5" /><path d="M12 7.5V12l3 2" /></svg>
        </span>
        <div>
          <strong>This needs a memory service update</strong>
          <p>{p.words} The update is planned as <b>{p.card}</b>; this fills in by itself when it lands.</p>
        </div>
      </div>
      {children && <div className="ui-pending-ghost" aria-hidden="true">{children}</div>}
    </section>
  )
}

/** Grey outline blocks for a part that is not answered yet. */
export const Ghost = ({ h = 18, w = '60%' }: { h?: number; w?: number | string }) => <i className="ui-ghost" style={{ height: h, width: w }} />

/* ---------------------------------------------------------------- toasts */
interface Toast { id: number; text: ReactNode; undo?: () => void; tone?: 'ok' | 'bad' }
const ToastContext = createContext<(toast: Omit<Toast, 'id'>, ms?: number) => void>(() => undefined)
export const useToast = () => useContext(ToastContext)

/** One toast at a time, bottom centre; Undo lasts as long as the toast. */
export function ToastHost({ children }: { children: ReactNode }) {
  const [toast, setToast] = useState<Toast>()
  const timer = useRef<number>(undefined)
  const show = useCallback((next: Omit<Toast, 'id'>, ms = 8000) => {
    window.clearTimeout(timer.current)
    setToast({ ...next, id: Date.now() })
    timer.current = window.setTimeout(() => setToast(undefined), ms)
  }, [])
  useEffect(() => () => window.clearTimeout(timer.current), [])
  const value = useMemo(() => show, [show])
  return (
    <ToastContext.Provider value={value}>
      {children}
      <div className="ui-toast-slot" aria-live="polite">
        {toast && (
          <div key={toast.id} className={`ui-toast ${toast.tone ?? 'ok'}`}>
            <span>{toast.text}</span>
            {toast.undo && <button type="button" className="st-btn sm" onClick={() => { toast.undo?.(); setToast(undefined) }}>Undo</button>}
          </div>
        )}
      </div>
    </ToastContext.Provider>
  )
}

/** Relative time in plain words, with the exact time for a title. */
export function ago(value?: string | number | null, now = Date.now()): string {
  const t = typeof value === 'number' ? value : Date.parse(value ?? '')
  if (!Number.isFinite(t)) return 'not reported'
  const s = Math.round((now - t) / 1000)
  if (s < -60) return 'in the future'
  if (s < 45) return 'just now'
  const m = Math.round(s / 60)
  if (m < 60) return `${m} min ago`
  const h = Math.round(m / 60)
  if (h < 24) return `${h} h ago`
  const d = Math.round(h / 24)
  if (d < 14) return `${d} d ago`
  return new Date(t).toLocaleDateString('en-GB', { day: 'numeric', month: 'short' })
}
export const exact = (value?: string | number | null) => {
  const t = typeof value === 'number' ? value : Date.parse(value ?? '')
  return Number.isFinite(t) ? new Date(t).toLocaleString() : undefined
}
export function When({ at }: { at?: string | number | null }) {
  return <time dateTime={typeof at === 'string' ? at : undefined} title={exact(at)}>{ago(at)}</time>
}

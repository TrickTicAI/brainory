import { useEffect, useId, useRef, useState, type KeyboardEvent, type ReactNode } from 'react'
import { CheckIcon, CopyIcon, InfoIcon, RefreshIcon, WarningIcon } from './icons'
import { errorWords } from './words'

/**
 * The parts every page is built from, copied from the ADE's Settings kit
 * (example-project apps/web/src/settings/kit.tsx at 43707fe77): a page header,
 * a status header, cards, and rows with the words on the left and one compact
 * control on the right. Same class names, so both sets of pages share one look.
 */

export type PageTone = 'look' | 'work' | 'agents' | 'hosts' | 'app' | 'danger'
export type Tone = 'ok' | 'warn' | 'bad' | 'info' | 'off'

export function PageHeader({ icon, tone = 'app', title, children, actions }: {
  icon: ReactNode; tone?: PageTone; title: ReactNode; children?: ReactNode; actions?: ReactNode
}) {
  return <header className="st-page-header">
    <span className={`st-page-icon tone-${tone}`} aria-hidden="true">{icon}</span>
    <div className="st-page-words"><h2>{title}</h2>{children && <p>{children}</p>}</div>
    {actions && <div className="st-page-actions">{actions}</div>}
  </header>
}

/** A page's state in one glance: "Memory's models are working", "Judge needs attention". */
export function StatusHeader({ icon, tone = 'ok', title, children, side }: {
  icon: ReactNode; tone?: Tone; title: ReactNode; children?: ReactNode; side?: ReactNode
}) {
  return <section className={`st-status tone-${tone}`}>
    <span className="st-status-icon" aria-hidden="true">{icon}</span>
    <div className="st-status-words"><h3>{title}</h3>{children && <p>{children}</p>}</div>
    {side && <div className="st-status-side">{side}</div>}
  </section>
}

export function Card({ id, title, lead, actions, children, footer, flush = false, testId }: {
  id?: string; title?: ReactNode; lead?: ReactNode; actions?: ReactNode; children?: ReactNode; footer?: ReactNode
  /** Children draw their own padding (tables that reach the card's edges). */
  flush?: boolean; testId?: string
}) {
  return <section id={id} className="st-card" data-testid={testId}>
    {(title || actions) && <header className="st-card-head">
      <div className="st-card-words">{title && <h3>{title}</h3>}{lead && <p>{lead}</p>}</div>
      {actions && <div className="st-card-actions">{actions}</div>}
    </header>}
    <div className={flush ? 'st-card-body flush' : 'st-card-body'}>{children}</div>
    {footer && <footer className="st-card-foot">{footer}</footer>}
  </section>
}

/** Words on the left, one compact control on the right. `after` takes the row's full width underneath (a notice, a progress bar). */
export function Row({ label, description, children, after, align = 'center', htmlFor, testId }: {
  label: ReactNode; description?: ReactNode; children?: ReactNode; after?: ReactNode
  align?: 'center' | 'top'; htmlFor?: string; testId?: string
}) {
  return <div className={`st-row ${align === 'top' ? 'top' : ''}`} data-testid={testId}>
    <div className="st-row-words">
      {htmlFor ? <label className="st-row-label" htmlFor={htmlFor}>{label}</label> : <div className="st-row-label">{label}</div>}
      {description && <div className="st-row-desc">{description}</div>}
    </div>
    {children !== undefined && <div className="st-row-control">{children}</div>}
    {after && <div className="st-row-after">{after}</div>}
  </div>
}

export interface Option<T> { value: T; label: ReactNode }

/** Two to five fixed choices, all visible at once. Arrow keys move within it, like a radio group. */
export function Segmented<T extends string | number>({ label, value, options, onChange, small = false }: {
  label: string; value: T; options: Option<T>[]; onChange: (value: T) => void; small?: boolean
}) {
  const onKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    const keys = ['ArrowRight', 'ArrowDown', 'ArrowLeft', 'ArrowUp', 'Home', 'End']
    if (!keys.includes(event.key)) return
    const index = Math.max(0, options.findIndex(option => option.value === value))
    const next = event.key === 'Home' ? 0 : event.key === 'End' ? options.length - 1
      : event.key === 'ArrowRight' || event.key === 'ArrowDown' ? (index + 1) % options.length : (index + options.length - 1) % options.length
    event.preventDefault()
    onChange(options[next].value)
    event.currentTarget.querySelectorAll<HTMLButtonElement>('[role="radio"]')[next]?.focus()
  }
  return <div className={`st-seg ${small ? 'sm' : ''}`} role="radiogroup" aria-label={label} onKeyDown={onKeyDown}>
    {options.map(option => {
      const on = option.value === value
      return <button key={String(option.value)} type="button" role="radio" aria-checked={on} tabIndex={on ? 0 : -1}
        className={on ? 'on' : ''} onClick={() => onChange(option.value)}>{option.label}</button>
    })}
  </div>
}

export function Pill({ tone = 'off', children }: { tone?: Tone; children: ReactNode }) {
  return <span className={`st-pill tone-${tone}`}><i aria-hidden="true" />{children}</span>
}

export function Notice({ tone = 'warn', children, action, role }: { tone?: Tone; children: ReactNode; action?: ReactNode; role?: 'alert' | 'status' }) {
  return <div className={`st-notice tone-${tone}`} role={role}>
    {tone === 'ok' ? <CheckIcon size={15} /> : tone === 'info' ? <InfoIcon size={15} /> : <WarningIcon size={15} />}
    <span className="st-notice-words">{children}</span>
    {action && <span className="st-notice-action">{action}</span>}
  </div>
}

/** The same empty state everywhere: what is missing, then the next step. */
export function EmptyState({ title, children, icon, action }: { title: ReactNode; children?: ReactNode; icon?: ReactNode; action?: ReactNode }) {
  return <div className="st-empty">
    {icon && <span className="st-empty-icon" aria-hidden="true">{icon}</span>}
    <strong>{title}</strong>
    {children && <span>{children}</span>}
    {action}
  </div>
}

export function Loading({ children }: { children: string }) {
  return <div className="st-loading" role="status"><span className="st-spinner" aria-hidden="true" />{children}</div>
}

/** One error card with Retry for every page that reads the service. */
export function LoadError({ error, onRetry, busy }: { error: unknown; onRetry: () => void; busy?: boolean }) {
  return <Notice tone="bad" role="alert" action={<button type="button" className="st-btn sm" disabled={busy} onClick={onRetry}><RefreshIcon size={13} />Try again</button>}>
    {errorWords(error)}
  </Notice>
}

export function Facts({ items, className = '' }: { items: { label: string; value: ReactNode }[]; className?: string }) {
  return <span className={`st-facts ${className}`}>
    {items.map(item => <span key={item.label} className="st-fact">{item.label} <b>{item.value}</b></span>)}
  </span>
}

/** A bar for a share of a whole. React sets the width through the style object, which a strict content policy allows. */
export function Bar({ value, max, label }: { value: number; max: number; label: string }) {
  const percent = max > 0 ? Math.max(0, Math.min(100, (value / max) * 100)) : 0
  return <span className="st-bar" role="img" aria-label={label}><i style={{ width: `${percent}%` }} /></span>
}

export function CopyButton({ text, label = 'Copy' }: { text: string; label?: string }) {
  const [copied, setCopied] = useState(false)
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined)
  useEffect(() => () => clearTimeout(timer.current), [])
  return <button type="button" className="st-btn sm" onClick={async () => {
    try { await navigator.clipboard.writeText(text) } catch { return }
    setCopied(true)
    clearTimeout(timer.current)
    timer.current = setTimeout(() => setCopied(false), 2200)
  }}>{copied ? <CheckIcon size={13} /> : <CopyIcon size={13} />}{copied ? 'Copied' : label}</button>
}

/**
 * The only two pop-ups in the site are built on this: a confirm, and the Codex
 * device login. Escape or the backdrop closes it; focus starts inside and goes
 * back to where it was.
 */
export function Dialog({ title, children, onClose, actions, testId }: {
  title: string; children: ReactNode; onClose: () => void; actions: ReactNode; testId?: string
}) {
  const titleId = useId()
  const box = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const before = document.activeElement as HTMLElement | null
    const first = box.current?.querySelector<HTMLElement>('[data-autofocus]') ?? box.current
    first?.focus()
    return () => before?.focus?.()
  }, [])
  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === 'Escape') { event.stopPropagation(); onClose(); return }
    if (event.key !== 'Tab') return
    const stops = [...(box.current?.querySelectorAll<HTMLElement>('button:not(:disabled), a[href], input:not(:disabled)') ?? [])]
    if (!stops.length) return
    const first = stops[0]
    const last = stops[stops.length - 1]
    if (event.shiftKey && document.activeElement === first) { event.preventDefault(); last.focus() }
    else if (!event.shiftKey && document.activeElement === last) { event.preventDefault(); first.focus() }
  }
  return <div className="modal-backdrop" onMouseDown={event => { if (event.target === event.currentTarget) onClose() }}>
    <div ref={box} className="modal" role="dialog" aria-modal="true" aria-labelledby={titleId} tabIndex={-1} onKeyDown={onKeyDown} data-testid={testId}>
      <h2 id={titleId}>{title}</h2>
      {children}
      <div className="confirm-actions">{actions}</div>
    </div>
  </div>
}

/** Focus parks on Cancel, so a stray Enter never confirms. */
export function ConfirmDialog({ title, children, confirmLabel, danger = false, busy = false, onConfirm, onCancel }: {
  title: string; children: ReactNode; confirmLabel: string; danger?: boolean; busy?: boolean; onConfirm: () => void; onCancel: () => void
}) {
  return <Dialog title={title} onClose={onCancel} testId="confirm" actions={<>
    <button type="button" className="st-btn" data-autofocus onClick={onCancel}>Cancel</button>
    <button type="button" className={danger ? 'st-btn danger solid' : 'st-btn primary'} disabled={busy} onClick={onConfirm}>{confirmLabel}</button>
  </>}>{children}</Dialog>
}

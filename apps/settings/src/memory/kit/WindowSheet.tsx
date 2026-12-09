import type { ReactNode } from 'react'
import { WarningIcon } from '../../icons'
import './kit.css'

/**
 * What the memory screens show after one of them failed, in the ADE's look
 * (example-project apps/web/src/workspace-kit/WindowSheet.tsx at 5725c08e1):
 * one card with a warning or a spinner, a title, a sentence and buttons. Here
 * it sits in the page instead of over a dimmed app, because the screens are
 * pages of this site and not a window above terminals.
 */
export function WindowSheet({ title, children, error = false, onRetry, onClose, closeLabel = 'Close' }: {
  title: string
  children?: ReactNode
  /** A failure: role alert, the warning glyph, and Try again when `onRetry` is given. */
  error?: boolean
  onRetry?: () => void
  onClose?: () => void
  closeLabel?: string
}) {
  return <div className="window-sheet-layer">
    <div className="modal window-sheet" role={error ? 'alert' : 'status'} data-error={error || undefined}>
      <span className="window-sheet-icon" aria-hidden="true">{error ? <WarningIcon size={20} /> : <span className="st-spinner" />}</span>
      <h2>{title}</h2>
      {children && <p>{children}</p>}
      <div className="window-sheet-actions">
        {onRetry && <button type="button" className="st-btn primary" onClick={onRetry}>Try again</button>}
        {onClose && <button type="button" className="st-btn" onClick={onClose}>{closeLabel}</button>}
      </div>
    </div>
  </div>
}

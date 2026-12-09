/**
 * A one-shot hand-over between pages: Ctrl K and Home set what the next page
 * should do (ask a question, focus an entity, open "remember"), and that page
 * takes it once. Never put in the address: questions are text, and the
 * address carries opaque ids only (memory/navigation.ts).
 */
export interface Intent {
  ask?: string
  remember?: string
  focusEntity?: string
  /** Which Ask memory tab to open. */
  askTab?: 'ask' | 'cases' | 'deliveries'
}
let pending: Intent = {}
export function setIntent(next: Intent) {
  pending = { ...pending, ...next }
}
export function takeIntent<K extends keyof Intent>(key: K): Intent[K] {
  const value = pending[key]
  delete pending[key]
  return value
}

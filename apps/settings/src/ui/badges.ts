import { useSyncExternalStore } from 'react'

/**
 * Numbers the menu shows beside a page, published by the screens that read
 * them (Home and Review publish the review count, Health its alarms). The
 * menu never asks the service itself.
 */
export interface Badges {
  review?: number
  /** Alarms on the Health screen: their count and how serious. */
  health?: { count: number; tone: 'warn' | 'bad' }
}
let value: Badges = {}
const listeners = new Set<() => void>()
export function publishBadges(next: Partial<Badges>) {
  const merged = { ...value, ...next }
  if (JSON.stringify(merged) === JSON.stringify(value)) return
  value = merged
  for (const listener of listeners) listener()
}
export function clearBadges() {
  value = {}
  for (const listener of listeners) listener()
}
const subscribe = (listener: () => void) => {
  listeners.add(listener)
  return () => listeners.delete(listener)
}
export const useBadges = () => useSyncExternalStore(subscribe, () => value, () => value)

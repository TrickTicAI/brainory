import type { LookupReliability } from '../types'
const object = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v)
const count = (v: unknown) => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0
const rate = (v: unknown) => v === null || typeof v === 'number' && Number.isFinite(v) && v >= 0 && v <= 1
export function lookupReliability(v: unknown): LookupReliability | null {
  if (!object(v) || typeof v.window_start !== 'string' || typeof v.window_end !== 'string'
    || !['requests', 'completed', 'failed', 'degraded', 'interrupted', 'pending'].every(k => count(v[k]))
    || !rate(v.failure_rate) || !rate(v.degraded_rate) || !object(v.providers) || !object(v.alarms)
    || !Object.values(v.alarms).every(a => typeof a === 'boolean') || !object(v.thresholds)
    || !rate(v.thresholds.failure_rate) || !rate(v.thresholds.degraded_rate) || !count(v.thresholds.minimum_calls)) return null
  for (const p of Object.values(v.providers)) {
    if (!object(p) || !['calls', 'completed', 'failed'].every(k => count(p[k])) || !rate(p.failure_rate) || !object(p.failure_classes)) return null
    if (!Object.values(p.failure_classes).every(c => object(c) && count(c.count) && rate(c.rate))) return null
  }
  return v as unknown as LookupReliability
}

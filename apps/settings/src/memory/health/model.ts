import { MemoryError, supports, type MemoryClient } from '../client'
import type { Capabilities } from '../types'
import { validLive } from '../quality/validation'
import type { Health, Population, Scoreboard } from './types'
export const label = (value: string) => value.replaceAll('_', ' ')
export const stamp = (value?: string | null) =>
  value && Number.isFinite(Date.parse(value)) ? new Date(value).toLocaleString() : 'Not reported'
export function fresh(value?: string | null, now = Date.now()) {
  const time = value ? Date.parse(value) : NaN
  return Number.isFinite(time) && time <= now + 60000 && now - time <= 15 * 60000
}
export function pulseState(h: Health, now = Date.now()) {
  if (!h.enabled) return 'Monitoring disabled'
  if (!h.checked_at) return 'Unknown — no worker snapshot'
  if (!fresh(h.checked_at, now)) return 'Stale worker snapshot'
  return (
    {
      healthy: 'No active pipeline alarm',
      degraded: 'Memory needs attention',
      dead: 'Memory traffic stopped',
      stale: 'Memory traffic is stale',
    }[h.state] ?? 'Unknown monitor state'
  )
}
export function eligible(p?: Population) {
  return (
    p?.purpose === 'user' &&
    Array.isArray(p.excluded) &&
    p.retired_labels_excluded === true &&
    ['probe', 'internal', 'setup', 'replay'].every((x) => p.excluded?.includes(x))
  )
}
export function percentage(value: number | null | undefined, samples: number | undefined) {
  return samples &&
    samples > 0 &&
    typeof value === 'number' &&
    Number.isFinite(value) &&
    value >= 0 &&
    value <= 1
    ? `${(value * 100).toFixed(1)}%${samples < 5 ? ' · low sample' : ''}`
    : 'No scored data'
}
/** Bound legacy loose component objects before rendering; never silently truncate a response. */
export function bounded(value: unknown) {
  let nodes = 0
  const visit = (v: unknown, depth: number): boolean => {
    if (++nodes > 12000 || depth > 12) return false
    if (v === null || typeof v === 'boolean') return true
    if (typeof v === 'number') return Number.isFinite(v)
    if (typeof v === 'string') return v.length <= 16000
    if (Array.isArray(v)) return v.length <= 400 && v.every((x) => visit(x, depth + 1))
    return (
      typeof v === 'object' &&
      Object.keys(v).length <= 100 &&
      Object.values(v).every((x) => visit(x, depth + 1))
    )
  }
  return visit(value, 0)
}
export async function health(client: MemoryClient, signal: AbortSignal): Promise<Health> {
  const h = (await client.request<Health>('/health?include_diagnostics=false', signal)).data
  if (
    !bounded(h) ||
    !h ||
    typeof h.state !== 'string' ||
    typeof h.enabled !== 'boolean' ||
    (h.checked_at !== null && typeof h.checked_at !== 'string') ||
    !Array.isArray(h.reasons) ||
    !h.reasons.every((r) => r && typeof r.code === 'string' && typeof r.component === 'string') ||
    !h.components ||
    Array.isArray(h.components) ||
    !Object.values(h.components).every((v) => v && typeof v === 'object' && !Array.isArray(v)) ||
    (h.allowed_actions !== undefined &&
      (!Array.isArray(h.allowed_actions) || !h.allowed_actions.every((v) => typeof v === 'string'))) ||
    (h.activity &&
      (!Array.isArray(h.activity) ||
        !h.activity.every(
          (a) =>
            a &&
            typeof a.id === 'string' &&
            typeof a.stage === 'string' &&
            typeof a.state === 'string' &&
            typeof a.purpose === 'string',
        )))
  )
    throw new MemoryError('upstream_invalid_response')
  return h
}
export async function scoreboard(
  client: MemoryClient,
  days: number,
  signal: AbortSignal,
): Promise<Scoreboard> {
  const s = (await client.request<Scoreboard>(`/scoreboard?window_days=${days}&bucket=day`, signal)).data
  if (
    !bounded(s) ||
    !s?.window ||
    typeof s.window.generated_at !== 'string' ||
    !Number.isFinite(s.window.window_days) ||
    (s.live_quality != null && !validLive(s.live_quality))
  )
    throw new MemoryError('upstream_invalid_response')
  return s
}
export function canConfigure(caps: Capabilities, h: Health) {
  return (
    supports(caps, 'PUT', '/health/config') &&
    caps.scope.read_only === false &&
    typeof h.configuration?.enabled === 'boolean' &&
    Number.isInteger(h.configuration.stale_after_hours) &&
    h.configuration.stale_after_hours >= 1 &&
    h.configuration.stale_after_hours <= 720 &&
    Boolean(caps.fence) &&
    h.revision !== undefined &&
    h.allowed_actions?.includes('configure') === true
  )
}
export function guidance(code: string): string {
  if (/quota|rate_limit/.test(code))
    return 'The usage limit was reached. Check Models & costs and wait for the quota window before retrying.'
  if (/bad_json|judge.*unavailable|judge.*failed/.test(code))
    return 'The judge did not produce a usable decision. Check its model configuration; these attempts are not positive quality samples.'
  if (/unsupported/.test(code))
    return 'This client does not support the required controls. Upgrade it and verify policy coverage.'
  if (/offline|host_memory/.test(code)) return 'Reconnect the host and verify its memory client in Setup.'
  if (/excluded|paused|policy|off_scope/.test(code))
    return 'Work was blocked by effective capture policy. Review Capture & privacy; resuming does not replay excluded work.'
  if (/misconfigured/.test(code))
    return 'Correct the embedding service configuration. Retrying alone will not repair this fault.'
  if (/embedding_starved/.test(code))
    return 'Jobs finished without embedding the deferred items. Check the embedder and inspect the stalled work.'
  if (/review|candidate/.test(code))
    return 'Inspect the candidate review queue before pending evidence expires.'
  if (/pretool|recent_uninjected/.test(code))
    return 'Inspect recall scope and reusable evidence. Running a hook or writing a fact does not show it was useful.'
  if (/episodic_handoff/.test(code))
    return 'Inspect the writer and its session snapshots; preserve narration separately from reusable knowledge.'
  if (/timeout|outage|unavailable/.test(code))
    return 'The service could not complete this work. Check the connection and refresh before retrying.'
  return 'Inspect the affected work and its last check. Verify configuration and policy before retrying.'
}

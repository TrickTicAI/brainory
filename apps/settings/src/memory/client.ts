import { gradeDays } from './quality/GradeLifecycle'
import { lookupReliability } from './quality/reliability-validation'
import {
  SCORECARD_REPORT,
  scoreKeys,
  trendDays,
  type Binding,
  type Capabilities,
  type Detail,
  type Fence,
  type Filters,
  type History,
  type Item,
  type Measurement,
  type Page,
  type Policy,
  type ScoreSet,
  type ScorecardReport,
  type HelpingEvidence,
  type InjectionQuality,
  type ScorecardSection,
  type ScorecardUnavailable,
} from './types'
/** The namespace of extension operations in a capability answer. */
export const ROOT = '/api/memory/v1'
/**
 * Where requests go: relative, so the same build works at the site's address
 * and under `embed/` in the ADE's Memory window. The service that served this
 * page answers them for the signed-in owner; the browser holds no credential
 * this code can read (docs/specs/memory-embed.md).
 */
export const BASE = 'api/memory/v1'
/** Called when the service says the sign-in ended, so the site can show sign-in again. */
let signedOut: (() => void) | undefined
export function onSignedOut(handler: (() => void) | undefined) {
  signedOut = handler
}
export class MemoryError extends Error {
  constructor(
    readonly code: string,
    readonly status = 0,
    readonly requestId?: string,
    readonly retryAfter = 0,
  ) {
    super(explanation(code))
  }
}
export function explanation(code: string): string {
  const messages: Record<string, string> = {
    download_expired: 'This download expired. Refresh the job and request a new authorized download or export.',
    download_revoked: 'This export was revoked. Refresh the job; its old download cannot be reused.',
    host_offline: 'The resolver host is offline. Reconnect it, then refresh the evidence before retrying.',
    source_unavailable: 'The source adapter is unavailable. Verify the memory connection before retrying.',
    stale_revision: 'The operational revision changed. Refresh the evidence and review your draft again.',
    evidence_unavailable: 'Evidence is unavailable or erased. Review the remaining authorized expectations.',
    replay_unavailable: 'Replay inputs are unavailable. Review the case; no substitute was executed.',
    redaction_required: 'Review and redact the retained question and expectations before saving.',
    budget_unbounded: 'Replay cost cannot be bounded. No run was dispatched.',
    preview_stale: 'The impact preview expired or changed. Request a new preview and review it again.',
    unauthenticated: 'Your sign-in expired. Sign in again to view memory.',
    sign_in_required: 'Your sign-in expired. Sign in again to view memory.',
    origin_denied: 'This address is not allowed to use Memory. Open the site from its own address.',
    account_not_ready: 'This account has no memory to manage yet. Connect an agent first.',
    capability_denied: 'You do not have permission for this memory action.',
    policy_denied: 'The current policy does not allow this action.',
    not_found: 'This memory is unavailable or you no longer have access.',
    digest_drift: 'The approved batch changed. Refresh its exact snapshots and request renewed owner review.',
    expired: 'This approval expired. Refresh and request a new owner decision.',
    revoked: 'This delegation was revoked. It cannot execute.',
    batch_failed:
      'The batch failed atomically. No candidate was promoted. Refresh and review before retrying.',
    revision_conflict: 'This memory changed. Reload the current version and review your draft before saving.',
    policy_changed: 'The policy changed. Refresh and review before trying again.',
    authority_changed: 'The memory authority changed. Refresh this scope.',
    scope_changed: 'Access to this scope changed. Select a current scope.',
    deletion_changed: 'Data changed or was erased. Refresh before continuing.',
    cursor_expired: 'This result snapshot expired. Restart the list with your filters.',
    outcome_unknown:
      'The request may have committed. Check its receipt or retry the identical request; do not submit a new change.',
    coverage_incomplete: 'This memory service does not offer this operation.',
    feature_unconfigured: 'Memory is not configured for this account. Connect an agent first.',
    unavailable: 'Memory could not be reached. Retry when the connection is available.',
    rate_limited: 'Memory is busy. Wait for the retry delay before trying again.',
    upstream_invalid_response: 'The memory service returned an incompatible response. No result was applied.',
    report_unsupported:
      'This memory service sent a newer scorecard format than this app can read. Update the app to see the score.',
  }
  return messages[code] ?? 'Memory could not complete this request. Refresh and try again.'
}
export const clearsContent = (e: unknown) =>
  e instanceof MemoryError &&
  ([401, 403, 404, 410].includes(e.status) ||
    ['authority_changed', 'scope_changed', 'policy_changed', 'deletion_changed'].includes(e.code))
export function supports(caps: Capabilities | undefined, method: string, path: string): boolean {
  return Boolean(
    caps?.expires_at &&
      caps.expires_at * 1000 > Date.now() &&
      caps.operations.includes(`${method} /api/v1/memory${path}`),
  )
}
export function extension(caps: Capabilities | undefined, method: string, path: string): boolean {
  return Boolean(
    caps?.expires_at &&
      caps.expires_at * 1000 > Date.now() &&
      caps.operations.includes(`${method} ${ROOT}${path}`),
  )
}
export interface Mutation {
  readOnly?: boolean
  method: 'POST' | 'PATCH' | 'PUT'
  path: string
  body: unknown
  revision?: string | number
  key: string
  fence: Fence
}
export interface Reply<T> {
  data: T
  status: number
  receipt?: string
  requestId?: string
}
export class MemoryClient {
  constructor(
    readonly binding?: string,
    private readonly invalidated?: () => void,
  ) {}
  async request<T>(path: string, signal: AbortSignal, mutation?: Mutation): Promise<Reply<T>> {
    const headers: Record<string, string> = { 'X-Memory-Contract': 'ade.memory.facade.v1' }
    if (this.binding) headers['X-Memory-Binding'] = this.binding
    if (mutation) {
      headers['Content-Type'] = 'application/json'
      headers['Idempotency-Key'] = mutation.key
      headers['X-Memory-Policy-Epochs'] = JSON.stringify(mutation.fence.policy_epochs)
      if (mutation.revision !== undefined) headers['If-Match'] = `"${mutation.revision}"`
    }
    let response: Response
    try {
      response = await fetch(`${BASE}${path}`, {
        method: mutation?.method ?? 'GET',
        headers,
        body: mutation ? JSON.stringify(mutation.body) : undefined,
        signal: AbortSignal.any([signal, AbortSignal.timeout(20000)]),
        cache: 'no-store',
        credentials: 'same-origin',
      })
    } catch (error) {
      if (signal.aborted) throw error
      throw new MemoryError(mutation && !mutation.readOnly ? 'outcome_unknown' : 'unavailable')
    }
    let data: unknown
    try {
      data = response.status === 204 ? null : await response.json()
    } catch {
      throw new MemoryError(
        mutation && !mutation.readOnly ? 'outcome_unknown' : 'upstream_invalid_response',
        response.status,
      )
    }
    if (!response.ok) {
      const failure = data as { code?: string; request_id?: string }
      if (response.status === 401 && failure?.code === 'sign_in_required') signedOut?.()
      if (
        path !== '/controls/capabilities' &&
        ([401, 403].includes(response.status) ||
          ['policy_changed', 'authority_changed', 'scope_changed', 'deletion_changed'].includes(
            failure?.code ?? '',
          ))
      )
        this.invalidated?.()
      throw new MemoryError(
        failure?.code ?? 'unavailable',
        response.status,
        failure?.request_id,
        Math.min(60, Number(response.headers.get('retry-after')) || 0),
      )
    }
    return {
      data: data as T,
      status: response.status,
      receipt: response.headers.get('x-memory-receipt-id') ?? undefined,
      requestId: response.headers.get('x-memory-request-id') ?? undefined,
    }
  }
  async bindings(signal: AbortSignal) {
    const result = (await this.request<{ items: Binding[] }>('/bindings', signal)).data
    if (
      !Array.isArray(result?.items) ||
      !result.items.every(
        (b) => b.scope && typeof b.scope.binding_id === 'string' && typeof b.expires_at === 'number',
      )
    )
      throw new MemoryError('upstream_invalid_response')
    return result.items
  }
  async capabilities(signal: AbortSignal) {
    const caps = (await this.request<Capabilities>('/controls/capabilities', signal)).data
    if (
      !caps?.scope ||
      !Array.isArray(caps.operations) ||
      !caps.operations.every((op) => typeof op === 'string')
    )
      throw new MemoryError('upstream_invalid_response')
    return caps
  }
  async list(
    filters: Filters,
    cursor: string | undefined,
    offset: number,
    signal: AbortSignal,
  ): Promise<Page<Item>> {
    const query = new URLSearchParams({ limit: '50' })
    for (const [key, value] of Object.entries(filters)) if (value) query.set(key, String(value))
    if (cursor) query.set('cursor', cursor)
    else if (offset) query.set('offset', String(offset))
    const result = (await this.request<Page<Item>>(`/items?${query}`, signal)).data
    if (!Array.isArray(result?.items) || result.items.length > 200 || !result.items.every(validItem))
      throw new MemoryError('upstream_invalid_response')
    return result
  }
  async detail(id: string, signal: AbortSignal) {
    const detail = (await this.request<Detail>(`/items/${encodeURIComponent(id)}`, signal)).data
    if (!validItem(detail?.item) || !Array.isArray(detail.sources) || !Array.isArray(detail.reviews))
      throw new MemoryError('upstream_invalid_response')
    return detail
  }
  async currentDetail(id: string, signal: AbortSignal): Promise<Detail> {
    const seen = new Set<string>()
    let next = id
    // Corrections may create a different immutable ID; compare against its successor.
    for (let count = 0; count < 32; count++) {
      if (seen.has(next)) throw new MemoryError('upstream_invalid_response')
      seen.add(next)
      const detail = await this.detail(next, signal)
      if (!detail.item.superseded_by_id) return detail
      next = detail.item.superseded_by_id
    }
    throw new MemoryError('upstream_invalid_response')
  }
  async history(id: string, signal: AbortSignal) {
    const history = (await this.request<History>(`/items/${encodeURIComponent(id)}/history`, signal)).data
    if (
      !Array.isArray(history?.chain) ||
      !history.chain.every(validItem) ||
      !Array.isArray(history.write_decisions)
    )
      throw new MemoryError('upstream_invalid_response')
    return history
  }
  /** EX-27's account report, or its stored daily summaries. Takes no query: the service picks the projects. */
  async scorecard(daily: boolean, signal: AbortSignal): Promise<ScorecardReport> {
    const raw = (await this.request<unknown>(daily ? '/scorecard/daily-summary' : '/scorecard/report', signal)).data
    if (!record(raw)) throw new MemoryError('upstream_invalid_response')
    if (raw.contract_version !== SCORECARD_REPORT) throw new MemoryError('report_unsupported')
    const target = raw.target,
      scale = raw.scale
    if (
      typeof target !== 'number' ||
      typeof scale !== 'number' ||
      !(target > 0 && target <= scale) ||
      !Array.isArray(raw.projects) ||
      raw.projects.length > 2000
    )
      throw new MemoryError('upstream_invalid_response')
    return {
      target,
      scale,
      generated_at: text(raw.generated_at) ?? '',
      day: text(raw.day),
      partial: raw.partial === true,
      summary: section(raw.summary, scale),
      projects: raw.projects.map((row) => {
        if (!record(row) || typeof row.binding_id !== 'string') throw new MemoryError('upstream_invalid_response')
        const identity = {
          binding_id: row.binding_id,
          project: text(row.project) ?? '',
          scope_type: text(row.scope_type) ?? '',
        }
        const body = section(row, scale)
        return 'unavailable' in body
          ? { ...identity, ...body }
          : {
              ...identity,
              ...body,
              daily_summary: row.daily_summary === undefined ? undefined : section(row.daily_summary, scale),
            }
      }),
    }
  }
  async policy(level: string, session: string | undefined, signal: AbortSignal) {
    const policy = (
      await this.request<Policy>(
        `/controls/policy?level=${level}${level === 'session' && session ? `&session_id=${encodeURIComponent(session)}` : ''}`,
        signal,
      )
    ).data
    if (
      !policy?.desired ||
      !policy.effective ||
      policy.revision === undefined ||
      !['learn', 'read_only', 'off'].includes(policy.effective.mode) ||
      !['learn', 'read_only', 'off', 'inherit'].includes(policy.desired.mode)
    )
      throw new MemoryError('upstream_invalid_response')
    if (policy.level !== level || (level === 'session' && policy.session_id !== session))
      throw new MemoryError('scope_changed', 409)
    return policy
  }
}

function validItem(value: Item): boolean {
  return Boolean(
    value &&
      typeof value.id === 'string' &&
      typeof value.title === 'string' &&
      typeof value.content === 'string' &&
      value.scope &&
      typeof value.scope.type === 'string',
  )
}

const record = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value)
const text = (value: unknown) => (typeof value === 'string' && value.length <= 400 ? value : null)
const NO_REASON = 'The memory service gave no reason.'
/** Anything that is not a finite number is missing, and missing always has words. */
function measurement(value: unknown, low: number, high: number): Measurement {
  const v = record(value) ? value : {}
  const number = typeof v.value === 'number' && Number.isFinite(v.value) ? v.value : null
  if (number !== null && (number < low || number > high)) throw new MemoryError('upstream_invalid_response')
  return {
    value: number,
    reason: number === null ? (text(v.reason) ?? NO_REASON) : null,
    ...(typeof v.available_projects === 'number' ? { available_projects: v.available_projects } : {}),
  }
}
function scores(value: unknown, low: number, high: number): ScoreSet {
  const v = record(value) ? value : {}
  return Object.fromEntries(scoreKeys.map((key) => [key, measurement(v[key], low, high)])) as ScoreSet
}
/** Non-negative finite numbers; shares stay within 0–1. Anything else drops the whole block. */
function numbers<T>(value: unknown, counts: string[], shares: string[], flags: string[]): T | undefined {
  if (!record(value)) return undefined
  const out: Record<string, unknown> = {}
  for (const key of counts) {
    const n = value[key]
    if (typeof n !== 'number' || !Number.isFinite(n) || n < 0) return undefined
    out[key] = n
  }
  for (const key of shares) {
    const n = value[key]
    if (n !== null && (typeof n !== 'number' || !Number.isFinite(n) || n < 0 || n > 1)) return undefined
    out[key] = n
  }
  for (const key of flags) out[key] = value[key] === true
  return out as T
}
function evidence(value: Record<string, unknown>): Partial<ScorecardSection> {
  const helping = numbers<HelpingEvidence>(value.helping_evidence, ['window_days', 'judged', 'cant_tell', 'minimum', 'max_margin'], ['helped'], ['enough'])
  const injection = numbers<InjectionQuality>(value.injection_quality,
    ['window_days', 'injected', 'decided', 'cant_tell', 'unchecked', 'precision_floor'], ['coverage', 'assessed_precision'], ['enough'])
  if (injection && record(value.injection_quality)) {
    const raw = value.injection_quality
    for (const key of ['distinct_items', 'distinct_sessions', 'missing_session_items', 'unknown_receipts'] as const) {
      if (key in raw) {
        const n = raw[key]
        injection[key] = typeof n === 'number' && Number.isSafeInteger(n) && n >= 0 ? n : null
      }
    }
    if (typeof raw.checked === 'number' && Number.isFinite(raw.checked) && raw.checked >= 0)
      injection.checked = raw.checked
    if ('population_bounds' in raw) {
      const b = raw.population_bounds
      injection.population_bounds = Array.isArray(b) && b.length === 2 &&
        b.every(n => typeof n === 'number' && Number.isFinite(n) && n >= 0 && n <= 1) && b[0] <= b[1]
        ? [b[0], b[1]] : null
    }
  }
  const projects = numbers<{ with_score: number; not_enough_yet: number }>(value.projects_helping, ['with_score', 'not_enough_yet'], [], [])
  return {
    definitions_version: text(value.definitions_version),
    aggregation: text(value.aggregation),
    ...(helping ? { helping_evidence: helping } : {}),
    ...(injection ? { injection_quality: injection } : {}),
    ...(projects ? { projects_helping: projects } : {}),
  }
}
function section(value: unknown, scale: number): ScorecardSection | ScorecardUnavailable {
  if (!record(value)) throw new MemoryError('upstream_invalid_response')
  if (!record(value.scores)) return { unavailable: text(value.reason) ?? NO_REASON }
  const trends = record(value.trends) ? value.trends : {},
    weekly = record(value.weekly) ? value.weekly : {}
  const count = (key: string) => measurement(weekly[key], 0, Number.MAX_SAFE_INTEGER)
  return {
    ...evidence(value),
    daily_grades: record(value.judge_queue) ? gradeDays(value.judge_queue.daily_grades) : undefined,
    lookup_reliability: lookupReliability(value.lookup_reliability),
    ...(record(value.automatic_health) ? { automatic_health: {
      ...Object.fromEntries(['legacy_unknown_events', 'composed_failed', 'composed_unfinished', 'composed_unknown', 'composed_skipped', 'composed_successful', 'output_acknowledged', 'selected_without_ack', 'legacy_lookups', 'eligible_boundaries', 'acknowledged_nonempty_boundaries', 'lookups', 'nonempty', 'skipped', 'injection_rate', 'empty_share', 'task_prompts', 'task_injection_rate', 'boundary_events', 'boundary_injection_rate', 'boundary_state_failures', 'out_of_boundary_injections', 'unclassified_receipts'].map((key) => {
        const n = (value.automatic_health as Record<string, unknown>)[key]
        return [key, typeof n === 'number' && Number.isFinite(n) && n >= 0 && (!['injection_rate', 'empty_share', 'task_injection_rate', 'boundary_injection_rate'].includes(key) || n <= 1) ? n : null]
      })) as { boundary_state_failures: number | null; out_of_boundary_injections: number | null; boundary_events: number | null; boundary_injection_rate: number | null; task_prompts: number | null; task_injection_rate: number | null; unclassified_receipts: number | null; skipped: number | null; lookups: number | null; nonempty: number | null; injection_rate: number | null; empty_share: number | null },
      sample_state: text(value.automatic_health.sample_state),
      near_empty: value.automatic_health.near_empty === true,
      fallback: value.automatic_health.fallback === true,
    } } : {}),
    ...(record(value.automatic_injection) ? { automatic_injection: Object.fromEntries(
      ['lookups', 'confirmed', 'unknown', 'injection_rate', 'empty_share', 'average_items', 'average_bytes', 'byte_coverage', 'global_share'].map((key) => {
        const n = (value.automatic_injection as Record<string, unknown>)[key]
        const max = ['lookups', 'confirmed', 'unknown', 'average_items', 'average_bytes'].includes(key) ? Number.MAX_SAFE_INTEGER : 1
        return [key, typeof n === 'number' && Number.isFinite(n) && n >= 0 && n <= max ? n : null]
      }),
    ) as unknown as NonNullable<ScorecardSection['automatic_injection']> } : {}),
    scores: scores(value.scores, 0, scale),
    trends: Object.fromEntries(
      trendDays.map((days) => [days, scores(trends[days], -scale, scale)]),
    ) as ScorecardSection['trends'],
    weekly: { saves: count('saves'), rejections: count('rejections'), cleanup: count('cleanup') },
    reasons: Array.isArray(value.reasons)
      ? value.reasons.filter((r): r is string => text(r) !== null).slice(0, 50)
      : [],
    latest_benchmark: measurement(value.latest_benchmark, -Number.MAX_VALUE, Number.MAX_VALUE),
    day: text(value.day),
    partial: value.partial === true,
  }
}

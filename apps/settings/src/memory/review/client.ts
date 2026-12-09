import { MemoryClient, MemoryError, supports } from '../client'
import type { Capabilities, Item, Page } from '../types'
import type { Approval, Candidate, CandidateDetail } from './types'
export const candidateStates = ['pending', 'deferred', 'promoted', 'rejected', 'merged']
export const approvalStates = ['pending', 'approved', 'executed', 'rejected', 'revoked', 'expired', 'stale']
export function terminal(c: Candidate) {
  return !['pending', 'deferred'].includes(c.status) || c.metadata?.queue_disposition?.terminal === true
}
export function ownerReason(c: Candidate) {
  return (
    c.owner_escalation_class ||
    (c.metadata?.review_policy === 'owner_required' || c.metadata?.promotion_policy === 'owner_review_only'
      ? 'Owner review required'
      : '')
  )
}
export function canDecide(
  caps: Capabilities,
  object: { revision?: string | number; allowed_actions?: string[] },
  family: string,
  action: string,
) {
  return (
    !caps.scope.read_only &&
    (action !== 'execute' || caps.scope.capabilities.includes('memory.execute_promotion')) &&
    Boolean(caps.fence) &&
    object.revision !== undefined &&
    Boolean(object.allowed_actions?.includes(action)) &&
    supports(caps, 'POST', `/${family}/{${family === 'candidates' ? 'candidate' : 'request'}_id}/${action}`)
  )
}
export function approvalAction(a: Approval, action: string, now = Date.now()) {
  if (!Number.isFinite(Date.parse(a.expires_at)) || Date.parse(a.expires_at) <= now) return false
  if (action === 'approve' || action === 'reject') return a.status === 'pending'
  if (action === 'revoke') return a.status === 'approved'
  return (
    action === 'execute' &&
    a.status === 'approved' &&
    a.delegation?.status === 'active' &&
    a.delegation.batch_digest === a.batch_digest &&
    Date.parse(a.delegation.expires_at) > now
  )
}
const validCandidate = (c: Candidate) =>
  c &&
  typeof c.id === 'string' &&
  typeof c.title === 'string' &&
  typeof c.content === 'string' &&
  typeof c.status === 'string' &&
  c.scope &&
  typeof c.scope.type === 'string'
/** Frozen DB snapshots use flat scope/source columns; display projections never alter the digest payload. */
export function snapshotCandidate(entry: Approval['candidates'][number]): Candidate {
  const raw = entry.snapshot.candidate
  return 'scope' in raw ? raw : { ...raw, scope: { type: raw.scope_type, id: raw.scope_id } }
}
export function snapshotSources(entry: Approval['candidates'][number]) {
  return entry.snapshot.sources.map((raw) => ('type' in raw ? raw : { ...raw, type: raw.source_type }))
}
export function validApproval(a: Approval): boolean {
  return Boolean(
    a &&
    typeof a.id === 'string' &&
    approvalStates.includes(a.status) &&
    typeof a.batch_digest === 'string' &&
    a.batch_digest.length &&
    Array.isArray(a.candidates) &&
    a.candidates.length > 0 &&
    a.candidates.length <= 50 &&
    a.candidate_count === a.candidates.length &&
    a.candidates.every((c) => c && typeof c.candidate_id === 'string') &&
    new Set(a.candidates.map((c) => c.candidate_id)).size === a.candidates.length &&
    a.candidates.every(
      (c) =>
        typeof c.snapshot_digest === 'string' &&
        c.snapshot &&
        c.snapshot.candidate &&
        validCandidate(snapshotCandidate(c)) &&
        c.candidate_id === c.snapshot.candidate.id &&
        Array.isArray(c.snapshot.sources),
    ),
  )
}
export async function reviewList(
  client: MemoryClient,
  approvals: boolean,
  status: string,
  query: string,
  cursor: string | undefined,
  offset: number,
  signal: AbortSignal,
): Promise<Page<Candidate | Approval>> {
  // The service lists the review queue by status and has no text search; it
  // refuses a list request that carries one. The search box therefore narrows
  // the page that was loaded (`matchesSearch`).
  const params = new URLSearchParams({ limit: '50', status })
  if (cursor) params.set('cursor', cursor)
  else if (offset) params.set('offset', String(offset))
  const data = (
    await client.request<Page<Candidate | Approval>>(
      `/${approvals ? 'review-requests' : 'candidates'}?${params}`,
      signal,
    )
  ).data
  if (
    !Array.isArray(data?.items) ||
    data.items.length > 200 ||
    !data.items.every((v) => (approvals ? validApproval(v as Approval) : validCandidate(v as Candidate)))
  )
    throw new MemoryError('upstream_invalid_response')
  const wanted = query.trim().toLowerCase()
  return wanted ? { ...data, items: data.items.filter((item) => matchesSearch(item, approvals, wanted)) } : data
}
/** Whether a loaded candidate, or any candidate of a loaded approval, mentions the search text. */
export function matchesSearch(item: Candidate | Approval, approval: boolean, wanted: string): boolean {
  const mentions = (c: Candidate) =>
    [c.title, c.content, c.summary].some((text) => typeof text === 'string' && text.toLowerCase().includes(wanted))
  return approval ? (item as Approval).candidates.some((entry) => mentions(snapshotCandidate(entry))) : mentions(item as Candidate)
}
export async function candidateDetail(client: MemoryClient, id: string, signal: AbortSignal) {
  const data = (await client.request<CandidateDetail>(`/candidates/${encodeURIComponent(id)}`, signal)).data
  if (
    !validCandidate(data?.candidate) ||
    data.candidate.id !== id ||
    !Array.isArray(data.sources) ||
    !Array.isArray(data.reviews)
  )
    throw new MemoryError('upstream_invalid_response')
  return data
}
export async function approvalDetail(client: MemoryClient, id: string, signal: AbortSignal) {
  const data = (await client.request<Approval>(`/review-requests/${encodeURIComponent(id)}`, signal)).data
  if (!validApproval(data) || data.id !== id) throw new MemoryError('upstream_invalid_response')
  return data
}

/** A duplicate merge cannot be an implicit workspace-to-project promotion. */
export function sameApplicability(candidate: Candidate, target: Item): boolean {
  const from = candidate.applicability,
    to = target.applicability
  if (
    !from ||
    !to ||
    candidate.scope.type !== target.scope.type ||
    candidate.scope.id !== target.scope.id ||
    from.kind !== to.kind
  )
    return false
  return from.workspace_id === to.workspace_id && (from.kind !== 'workspace' || Boolean(from.workspace_id))
}

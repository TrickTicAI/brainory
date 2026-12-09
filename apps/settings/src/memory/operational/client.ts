import { MemoryError, supports, type MemoryClient } from '../client'
import type { Capabilities, Page } from '../types'
import { revision, type Family, type Operational, type Pointer, type Procedure } from './types'
const strings = (v: unknown): v is string[] =>
  Array.isArray(v) && v.length <= 256 && v.every((x) => typeof x === 'string')
const fields = (value: object, names: string[]) =>
  names.every((name) => typeof (value as Record<string, unknown>)[name] === 'string')
const optionalStrings = (value: object, names: string[]) =>
  names.every(
    (name) =>
      (value as Record<string, unknown>)[name] == null ||
      typeof (value as Record<string, unknown>)[name] === 'string',
  )
export function validOperational(value: Operational, family: Family): boolean {
  if (
    !value ||
    typeof value.id !== 'string' ||
    !value.scope ||
    typeof value.scope.id !== 'string' ||
    !fields(value, ['status', 'updated_at']) ||
    !fields(value.scope, ['type', 'id']) ||
    (value.allowed_actions !== undefined && !strings(value.allowed_actions)) ||
    (value.applicability !== undefined &&
      (!value.applicability ||
        !fields(value.applicability, ['kind', 'provenance']) ||
        !optionalStrings(value.applicability, ['workspace_id', 'observation_id', 'commit'])))
  )
    return false
  if (family === 'pointers') {
    const p = value as Pointer,
      v = p.latest_validation
    return (
      typeof p.label === 'string' &&
      typeof p.current_revision_id === 'string' &&
      fields(p, ['resolver_kind', 'resolver_target_id']) &&
      strings(p.paths) &&
      Array.isArray(p.object_refs) &&
      p.object_refs.length <= 64 &&
      p.object_refs.every((r) => typeof r.id === 'string' && typeof r.type === 'string') &&
      (!v ||
        (v.pointer_id === p.id &&
          fields(v, ['id', 'status', 'evidence_status', 'requested_at']) &&
          typeof v.pointer_revision_id === 'string' &&
          Array.isArray(v.targets) &&
          v.targets.length <= 64 &&
          v.targets.every(
            (t) =>
              t &&
              fields(t, ['target_id', 'status', 'reason_code']) &&
              optionalStrings(t, ['canonical_path', 'evidence_fingerprint']),
          )))
    )
  }
  const p = value as Procedure
  return (
    typeof p.title === 'string' &&
    strings(p.steps) &&
    strings(p.success_criteria) &&
    (!p.outcomes ||
      (Array.isArray(p.outcomes) &&
        p.outcomes.length <= 200 &&
        p.outcomes.every(
          (o) => o && o.procedure_id === p.id && fields(o, ['id', 'run_id', 'status', 'created_at']),
        ))) &&
    (!p.latest_outcome ||
      (p.latest_outcome.procedure_id === p.id &&
        fields(p.latest_outcome, ['id', 'run_id', 'status', 'created_at'])))
  )
}
export async function list(
  client: MemoryClient,
  family: Family,
  signal: AbortSignal,
  cursor?: string,
): Promise<Page<Operational>> {
  const query = new URLSearchParams({ limit: '50' })
  if (cursor) query.set('cursor', cursor)
  const data = (await client.request<Page<Operational>>(`/${family}?${query}`, signal)).data
  // The pinned legacy source returns at most 500, without cursor support. Never infer completeness.
  if (
    !Array.isArray(data?.items) ||
    data.items.length > 500 ||
    !data.items.every((v) => validOperational(v, family)) ||
    new Set(data.items.map((v) => v.id)).size !== data.items.length
  )
    throw new MemoryError('upstream_invalid_response')
  return data
}
export async function reload(
  client: MemoryClient,
  family: Family,
  id: string,
  cursor: string | undefined,
  signal: AbortSignal,
) {
  const item = (await list(client, family, signal, cursor)).items.find((v) => v.id === id)
  if (!item) throw new MemoryError('not_found', 404)
  return item
}
export function canAct(caps: Capabilities, item: Operational, family: Family, action: string) {
  if (
    family === 'procedures' &&
    action === 'outcomes' &&
    (caps.fence?.mode !== 'learn' ||
      caps.fence.paused ||
      (item as Procedure).linkage_state !== 'available' ||
      !((item as Procedure).skill_version_id || (item as Procedure).workflow_resource_id))
  )
    return false
  return Boolean(
    caps.fence &&
      caps.coverage_complete &&
      !caps.scope.read_only &&
      caps.scope.capabilities.includes('memory.manage_content') &&
      (typeof revision(item) === 'number' ? Number.isFinite(revision(item)) : Boolean(revision(item))) &&
      item.memory_item_id &&
      item.allowed_actions?.includes(action) &&
      supports(caps, 'POST', `/${family}/{${family === 'pointers' ? 'pointer' : 'procedure'}_id}/${action}`),
  )
}
export function validationLabel(p: Pointer): string {
  const v = p.latest_validation
  if (!v) return 'Validation unavailable. Request an authorized host check.'
  if (v.pointer_revision_id !== p.current_revision_id)
    return 'Stale validation: evidence belongs to a different pointer revision.'
  if (v.error_code === 'host_offline' || p.host_state === 'offline')
    return 'Host offline. Reconnect the resolver host, then refresh before validating.'
  if (v.status !== 'succeeded' || v.evidence_status !== 'matched')
    return `Validation ${v.status}; evidence ${v.evidence_status}. Refresh after the host reports.`
  const a = p.applicability,
    b = v.applicability
  if (
    !a?.workspace_id ||
    !a.commit ||
    !a.observation_id ||
    !b?.workspace_id ||
    !b.commit ||
    !b.observation_id
  )
    return 'Target matched this pointer revision; workspace/commit applicability is unverified.'
  if (a.workspace_id !== b.workspace_id || a.commit !== b.commit || a.observation_id !== b.observation_id)
    return 'Target valid in another workspace or commit; this is not evidence for this revision.'
  if (a.stale || b.stale || a.dirty || b.dirty)
    return 'Target matched; stale or dirty workspace evidence needs a fresh check.'
  return 'Target matched the recorded workspace, commit and pointer revision. Current checkout applicability still requires its own observation.'
}
export function repairPaths(text: string): string[] {
  const paths = [
    ...new Set(
      text
        .split('\n')
        .map((p) => p.trim())
        .filter(Boolean),
    ),
  ]
  if (
    paths.length > 64 ||
    paths.some(
      (p) =>
        p.length > 500 ||
        p.startsWith('/') ||
        p.includes('\\') ||
        /^[a-zA-Z]:/.test(p) ||
        p.split('/').some((s) => !s || s === '.' || s === '..'),
    )
  )
    throw new Error('Use at most 64 normalized project-relative paths without traversal.')
  return paths
}
export function validOutcome(run: string, status: string, score: string, notes: string): boolean {
  const n = Number(score)
  return (
    /^run_[a-zA-Z0-9_-]+$/.test(run) &&
    run.length <= 128 &&
    ['succeeded', 'failed', 'partial', 'abandoned'].includes(status) &&
    score.trim() !== '' &&
    Number.isFinite(n) &&
    n >= -1 &&
    n <= 1 &&
    !(status === 'succeeded' && n < 0) &&
    !(['failed', 'abandoned'].includes(status) && n > 0) &&
    notes.trim().length > 0 &&
    notes.length <= 4000
  )
}

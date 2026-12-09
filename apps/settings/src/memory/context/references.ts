export interface ReferenceStatus {
  schema: 'ade.memory.reference.v1'
  freshness: 'fresh' | 'partial' | 'stale' | 'unavailable'
  identity?: { repository_id: string; repository: string; main_ref: string; board_ref: string }
  source_revision?: number
  snapshot_id?: string | null
  snapshot_revision?: number
  indexed_commits?: { main: string; board: string | null } | null
  observed_commits?: { main: string; board: string | null } | null
  indexed_at?: string | null
  sections: { kind: string; status: string; error?: string | null; row_count: number; edge_count: number }[]
  coverage: string[]
  workspace_applicability: 'unverified'
  refresh_available: boolean
}
export interface ReferenceEntry {
  id: string
  title: string
  summary: string
  index_kind: string
  source_kind: string
  source_ref: string
  source_revision: string
  derived_from_commit: string
  summary_provenance: string
  anchor: { path: string; line_start: number; line_end: number }
}
export interface ReferencePage {
  entries: ReferenceEntry[]
  snapshot_id: string
  snapshot_revision: number
  next_cursor: string | null
}
const commit = (v: unknown) => typeof v === 'string' && /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(v)
const kinds = ['repository', 'api', 'schema', 'contracts', 'decisions', 'board', 'history']
const count = (v: unknown) => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0 && v <= 100000
export function validReferenceStatus(v: ReferenceStatus, repository?: string): boolean {
  return Boolean(
    v && v.schema === 'ade.memory.reference.v1' &&
    ['fresh', 'partial', 'stale', 'unavailable'].includes(v.freshness) &&
    v.workspace_applicability === 'unverified' && typeof v.refresh_available === 'boolean' &&
    Array.isArray(v.sections) && v.sections.length <= 7 &&
    v.sections.every((s) => s && kinds.includes(s.kind) && ['complete', 'partial', 'unavailable'].includes(s.status) && count(s.row_count) && count(s.edge_count) && (s.error == null || ['source_unavailable', 'partial_source_coverage'].includes(s.error))) &&
    new Set(v.sections.map((s) => s.kind)).size === v.sections.length &&
    Array.isArray(v.coverage) && v.coverage.length <= 32 && v.coverage.every((s) => typeof s === 'string') &&
    (!v.identity || (v.identity.repository_id === repository && ['repository', 'main_ref', 'board_ref'].every((k) => typeof (v.identity as unknown as Record<string, unknown>)[k] === 'string'))) &&
    (!v.indexed_commits || (commit(v.indexed_commits.main) && (v.indexed_commits.board == null || commit(v.indexed_commits.board)))) &&
    (!v.observed_commits || (commit(v.observed_commits.main) && (v.observed_commits.board == null || commit(v.observed_commits.board)))) &&
    (!v.snapshot_id || (Number.isSafeInteger(v.snapshot_revision) && Number.isSafeInteger(v.source_revision)))
  )
}
export function validReferencePage(v: ReferencePage, status: ReferenceStatus): boolean {
  return Boolean(v && v.snapshot_id === status.snapshot_id && v.snapshot_revision === status.snapshot_revision &&
    (v.next_cursor == null || (typeof v.next_cursor === 'string' && v.next_cursor.length <= 256)) &&
    Array.isArray(v.entries) && v.entries.length <= 50 && v.entries.every((r) => r &&
      ['id', 'title', 'summary', 'index_kind', 'source_kind', 'source_ref', 'source_revision', 'derived_from_commit'].every((k) => typeof (r as unknown as Record<string, unknown>)[k] === 'string') &&
      r.derived_from_commit === status.indexed_commits?.main && r.summary_provenance === 'deterministic_source' &&
      kinds.includes(r.index_kind) && (r.index_kind !== 'board' || r.source_revision === status.indexed_commits?.board) &&
      r.anchor && typeof r.anchor.path === 'string' && r.anchor.path.length <= 1024 && !r.anchor.path.startsWith('/') && !r.anchor.path.includes('\\') && !r.anchor.path.includes(':') && ![...r.anchor.path].some((c) => c.charCodeAt(0) < 32 || c.charCodeAt(0) === 127) &&
      !r.anchor.path.split('/').some((p) => !p || p === '..' || p === '.') && Number.isSafeInteger(r.anchor.line_start) && r.anchor.line_start > 0 && Number.isSafeInteger(r.anchor.line_end) && r.anchor.line_end >= r.anchor.line_start))
}

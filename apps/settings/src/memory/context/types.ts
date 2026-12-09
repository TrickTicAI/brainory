export const sectionNames = [
  'work_scope',
  'code_anchors',
  'schema',
  'contracts',
  'decisions',
  'experiential_gotchas',
  'history',
] as const
export interface Provenance {
  plane: string
  source_kind: string
  source_ref: string
  revision: string
  derived_from_commit?: string | null
  path?: string | null
}
export interface PackEntry {
  entry_id: string
  summary?: string
  title?: string
  path?: string
  memory_item_id?: string
  provenance: Provenance[]
}
export interface Pack {
  pack_id: string
  schema_version: string
  data_policy: string
  generated_at: string
  reference_snapshot: {
    repository: string
    derived_from_commit?: string | null
    head_commit?: string | null
    indexed_at?: string | null
    freshness_state: string
  }
  budget: { max_tokens: number; used_tokens: number; truncated: boolean; estimator: string }
  sections: Partial<
    Record<
      (typeof sectionNames)[number],
      {
        status: string
        status_reason?: string | null
        entries: PackEntry[]
        budget?: { omitted_entries: number }
      }
    >
  >
  warnings: string[]
}
export interface TaskReady {
  latest?: {
    task_ready_eval_id: string
    completed_at: string
    status: string
    gate_status: string
    regressed: boolean
    eligible_count: number
    observation_count: number
    minimum_sample_size: number
    task_ready_rate?: number | null
    no_data_reason?: string | null
    baseline_eval_count: number
    baseline_days_required: number
    ineligible_reasons: Record<string, number>
    section_diagnostics: {
      section: string
      execution_count: number
      yielded_execution_count: number
      yield_rate?: number | null
    }[]
  } | null
}
export function validPack(p: Pack): boolean {
  return Boolean(
    p &&
      typeof p.pack_id === 'string' &&
      typeof p.generated_at === 'string' &&
      p.reference_snapshot &&
      typeof p.reference_snapshot.repository === 'string' &&
      p.budget &&
      Number.isFinite(p.budget.used_tokens) &&
      p.sections &&
      Array.isArray(p.warnings) &&
      p.warnings.every((s) => typeof s === 'string') &&
      Object.entries(p.sections).length <= 7 &&
      Object.values(p.sections).every(
        (s) =>
          s &&
          typeof s.status === 'string' &&
          Array.isArray(s.entries) &&
          s.entries.length <= 256 &&
          s.entries.every(
            (e) =>
              typeof e.entry_id === 'string' &&
              Array.isArray(e.provenance) &&
              e.provenance.every((r) => typeof r.source_ref === 'string'),
          ),
      ),
  )
}
export function rate(value: number | null | undefined, count: number): string {
  return count > 0 && value != null && Number.isFinite(value) && value >= 0 && value <= 1
    ? `${Math.round(value * 100)}%${count < 5 ? ' · low sample' : ''}`
    : 'Unavailable; no scored evidence'
}

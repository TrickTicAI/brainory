import type { Applicability } from '../types'
export interface OperationalBase {
  id: string
  memory_item_id?: string | null
  scope: { type: string; id: string }
  status: string
  revision?: string | number
  allowed_actions?: string[]
  applicability?: Applicability
  updated_at: string
}
export interface Validation {
  id: string
  pointer_id: string
  pointer_revision_id: string
  host_id?: string | null
  project_observation_id?: string | null
  status: string
  evidence_status: string
  requested_at: string
  completed_at?: string | null
  error_code?: string | null
  applicability?: Applicability
  targets: {
    target_id: string
    kind: string
    status: string
    reason_code: string
    canonical_path?: string | null
    evidence_fingerprint?: string | null
  }[]
}
export interface Pointer extends OperationalBase {
  label: string
  current_revision_id: string
  resolver_kind: string
  resolver_target_id: string
  paths: string[]
  object_refs: { type: string; id: string }[]
  broken_reason?: string | null
  latest_validation?: Validation | null
  host_state?: string
}
export interface Outcome {
  id: string
  procedure_id: string
  procedure_revision_id?: string | number
  run_id: string
  status: string
  usefulness_score?: number | null
  notes?: string | null
  created_at: string
}
export interface Procedure extends OperationalBase {
  title: string
  skill_version_id?: string | null
  workflow_resource_id?: string | null
  steps: string[]
  success_criteria: string[]
  latest_outcome?: Outcome | null
  outcomes?: Outcome[]
  outcomes_complete?: boolean
  successful_outcomes: number
  failed_outcomes: number
  linkage_state?: string
}
export type Family = 'pointers' | 'procedures'
export type Operational = Pointer | Procedure
export const title = (item: Operational) => ('label' in item ? item.label : item.title)
export const revision = (item: Operational) =>
  'current_revision_id' in item ? item.current_revision_id : item.revision

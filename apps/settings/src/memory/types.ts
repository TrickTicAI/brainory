/** Facade transport + source-compatible item bodies. Missing extension fields never imply support. */
export interface Scope {
  tenant_id: string
  actor_id: string
  authority_id: string
  authority_epoch: number
  binding_id: string
  binding_revision: number
  grant_revision: number
  repository_id: string | null
  scope_type: string
  upstream_owner_id: string
  upstream_project_id: string
  capabilities: string[]
  sensitivities: string[]
  read_only: boolean
}
export interface Binding {
  scope: Scope
  expires_at: number
}
export type Mode = 'learn' | 'read_only' | 'off'
export interface Fence {
  policy_epochs: number[]
  permission_revision: number
  deletion_watermark: number
  mode: Mode
  paused: boolean
}
export interface Capabilities {
  scope: Scope
  operations: string[]
  fence?: Fence
  expires_at?: number
  coverage_complete?: boolean
  state?: string
  reason?: string
  coverage?: { component_id: string; state: string; expires_at: number }[]
}
export interface Applicability {
  kind: string
  workspace_id?: string
  observation_id?: string
  commit?: string
  branch?: string
  dirty?: boolean
  /** The ADE's shape; this service's own items carry none (see `observation`). */
  provenance?: string
  stale?: boolean
  /** This service's shape: a workspace item names the observation it came from. */
  observation?: { workspace_id?: string; commit_oid?: string | null; branch_ref?: string | null; dirty?: boolean }
}
export interface Item {
  id: string
  title: string
  content: string
  summary: string
  kind: string
  status: string
  confidence: string
  sensitivity: string
  tags: string[]
  pinned: boolean
  scope: { type: string; id: string }
  created_at: string
  updated_at: string
  revision?: string | number
  is_latest?: boolean
  predecessor_id?: string
  superseded_by_id?: string | null
  valid_from?: string
  valid_to?: string | null
  recorded_from?: string
  recorded_to?: string | null
  staleness_flag?: string | null
  applicability?: Applicability
  trust_tier?: string
  allowed_actions?: string[]
}
export interface Source {
  id: string
  type: string
  source_id: string
  evidence_note?: string | null
  excerpt_ref?: string | null
  created_at: string
}
export interface Detail {
  item: Item
  sources: Source[]
  reviews: { id: string; decision: string; notes?: string | null; created_at: string }[]
  related_items?: { id: string; title: string }[]
}
export interface Page<T> {
  items: T[]
  total?: number
  next_cursor?: string | null
  snapshot_revision?: string
}
export interface History {
  chain: Item[]
  write_decisions: { id: string; operation?: string; reason?: string; created_at?: string }[]
}
export interface Policy {
  revision: number | string
  level: 'account' | 'project' | 'session'
  session_id?: string
  desired: { mode: Mode | 'inherit'; paused: boolean }
  effective: { mode: Mode; paused: boolean }
  inherited?: { mode: Mode; paused: boolean; from: string }
  locked?: boolean
  application: 'enforced' | 'pending' | 'unsupported' | 'stale'
  exclusions?: string[]
  allowed_processing_locations?: string[]
  diagnostic_content_consent?: boolean
}
export interface Filters {
  query: string
  status: string
  kind: string
  confidence: string
  sensitivity: string
  tag: string
  source: string
  order: string
  as_of: string
  workspace_id: string
  include_historical: boolean
}
export const initialFilters: Filters = {
  query: '',
  status: 'active',
  kind: '',
  confidence: '',
  sensitivity: '',
  tag: '',
  source: '',
  order: 'created_desc',
  as_of: '',
  workspace_id: '',
  include_historical: false,
}
export const kinds = ['semantic', 'procedural', 'episodic', 'pointer', 'note']
export const confidences = ['confirmed', 'likely', 'uncertain', 'outdated']
export const sensitivities = ['normal', 'internal', 'sensitive']
/** `memory.scorecard-report/v1`: a null value always carries the service's reason; zero is an observed zero. */
export const SCORECARD_REPORT = 'memory.scorecard-report/v1'
export interface Measurement {
  value: number | null
  reason: string | null
  available_projects?: number
}
export const scoreKeys = ['overall', 'used', 'helping', 'looked_after'] as const
export type ScoreKey = (typeof scoreKeys)[number]
export type ScoreSet = Record<ScoreKey, Measurement>
export const trendDays = ['1', '7', '30'] as const
export type TrendDays = (typeof trendDays)[number]
export interface AutomaticInjection {
  confirmed?: number | null
  unknown?: number | null
  injection_rate: number | null
  lookups: number | null
  empty_share: number | null
  average_items: number | null
  average_bytes: number | null
  byte_coverage: number | null
  global_share: number | null
}
/** Scorecard v5: Results' judged half. Can't tell is counted, never scored; mixed counts half. */
export interface HelpingEvidence {
  window_days: number
  judged: number
  cant_tell: number
  helped: number | null
  minimum: number
  max_margin: number
  enough: boolean
}
/** Scorecard v5: how much automatic memory was checked, and how much of what was checked helped. */
export interface InjectionQuality {
  unknown_receipts?: number | null
  checked?: number
  distinct_items?: number | null
  distinct_sessions?: number | null
  missing_session_items?: number | null
  population_bounds?: [number, number] | null
  window_days: number
  injected: number
  decided: number
  cant_tell: number
  unchecked: number
  coverage: number | null
  assessed_precision: number | null
  enough: boolean
  precision_floor: number
}
export interface LookupReliability {
  window_start: string
  window_end: string
  requests: number
  completed: number
  failed: number
  degraded: number
  interrupted: number
  pending: number
  failure_rate: number | null
  degraded_rate: number | null
  providers: Record<string, { calls: number; completed: number; failed: number; failure_rate: number | null;
    failure_classes: Record<string, { count: number; rate: number | null }> }>
  alarms: Record<string, boolean>
  thresholds: { failure_rate: number; degraded_rate: number; minimum_calls: number }
}
export interface ScorecardSection {
  daily_grades?: import('./quality/GradeLifecycle').GradeDay[]
  lookup_reliability?: LookupReliability | null
  automatic_health?: { legacy_unknown_events?: number | null; sample_state?: string | null; composed_failed?: number | null; composed_unfinished?: number | null; composed_unknown?: number | null; composed_skipped?: number | null; composed_successful?: number | null; output_acknowledged?: number | null; selected_without_ack?: number | null; legacy_lookups?: number | null; eligible_boundaries?: number | null; acknowledged_nonempty_boundaries?: number | null;  fallback?: boolean; boundary_state_failures?: number | null; out_of_boundary_injections?: number | null; boundary_events?: number | null; boundary_injection_rate?: number | null; task_prompts?: number | null; task_injection_rate?: number | null; unclassified_receipts?: number | null; skipped?: number | null; lookups: number | null; nonempty: number | null; injection_rate: number | null; empty_share: number | null; near_empty: boolean }
  automatic_injection?: AutomaticInjection
  /** Absent on days stored with earlier definitions. */
  definitions_version?: string | null
  aggregation?: string | null
  helping_evidence?: HelpingEvidence
  injection_quality?: InjectionQuality
  projects_helping?: { with_score: number; not_enough_yet: number }
  scores: ScoreSet
  trends: Record<TrendDays, ScoreSet>
  weekly: { saves: Measurement; rejections: Measurement; cleanup: Measurement }
  reasons: string[]
  latest_benchmark: Measurement
  day?: string | null
  partial?: boolean
}
/** A whole summary or stored day the service could not supply. */
export interface ScorecardUnavailable {
  unavailable: string
}
export interface ScorecardProject extends ScorecardSection {
  binding_id: string
  scope_type: string
  project: string
  daily_summary?: ScorecardSection | ScorecardUnavailable
}
export interface ScorecardReport {
  target: number
  scale: number
  generated_at: string
  day: string | null
  partial: boolean
  summary: ScorecardSection | ScorecardUnavailable
  projects: (ScorecardProject | (ScorecardUnavailable & { binding_id: string; project: string; scope_type: string }))[]
}

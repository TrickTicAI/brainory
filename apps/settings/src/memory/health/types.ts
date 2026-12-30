import type { MemoryLiveQuality, MemoryOutcomeHealth } from '../quality/source-types'
import type { TaskReady } from '../context/types'
export interface Reason {
  code: string
  component: string
  observed_at?: string | null
  message?: string
  candidate_id?: string | null
  job_id?: string
  setup_step?: string
}
/** Additive scoped adapter evidence. Absence never certifies a population. */
export interface Population {
  purpose: 'user'
  excluded: string[]
  retired_labels_excluded: boolean
}
export interface Health {
  state: string
  enabled: boolean
  checked_at: string | null
  pending_refresh?: boolean
  revision?: string | number
  allowed_actions?: string[]
  configuration?: { enabled: boolean; stale_after_hours: number }
  reasons: Reason[]
  components: Record<string, Record<string, unknown>>
  silence?: {
    window_hours: number
    injections_in_window: number
    activity_in_window: number
    last_injection_at: string | null
    last_activity_at: string | null
  }
  alarm?: { banner_snooze_hours: number; renotify_after_hours: number }
  activity?: Activity[]
  population?: Population
}
export interface Activity {
  id: string
  stage: string
  state: string
  purpose: string
  at?: string
  reason_code?: string
  job_id?: string
  candidate_id?: string
  item_id?: string
  setup_step?: string
  revision?: string | number
  allowed_actions?: string[]
}
export interface BriefingEvidence {
  selected: number
  shown: number
  omitted: number
  unknown_items: number
  sections: Record<string, { selected: number; shown: number; unknown: number }>
  receipts: number
  confirmed: number
  unknown_receipts: number
  confirmed_empty: number
  confirmation_coverage: number | null
  helpful: number
  mixed: number
  unhelpful: number
  unrated: number
  rating_coverage: number | null
  briefings: number
  passed: number
  failed: number
  unknown_outcomes: number
  outcome_coverage: number | null
  checker_enabled: boolean
  judged: number
  retrieval_sample: string | null
  missing_grade_telemetry: boolean
}
export interface Scoreboard {
  automatic_briefing?: BriefingEvidence
  window: {
    generated_at: string
    window_start: string
    window_end: string
    window_days: number
    bucket: string
  }
  corpus?: Record<string, number>
  usefulness?: {
    injections: number
    decided_injections: number
    positive: number
    negative: number
    mixed: number
    unknown: number
    usefulness_rate: number | null
    usefulness_coverage: number | null
  }
  promotion?: {
    candidates: number
    pending: number
    deferred: number
    promoted: number
    rejected: number
    merged: number
    promotion_rate: number | null
  }
  retrieval?: {
    latest: {
      status: string
      passed: boolean
      regressed: boolean
      evaluated_cases: number
      k: number
      f1_at_k: number | null
      hit_rate: number | null
      completed_at: string
    } | null
    evals_in_window: number
    regressions_in_window: number
  }
  retrieval_trend?: Record<string, unknown>[]
  pipeline?: Record<string, unknown>
  outcome_health?: MemoryOutcomeHealth | null
  live_quality?: MemoryLiveQuality | null
  task_ready?: TaskReady | null
  traffic_14d?: {
    day: string
    hook: number
    run: number
    mcp: number
    cli: number
  }[]
  population?: Population
}

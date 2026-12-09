// Source-compatible evidence DTOs, Metrix accepted baseline 2f02e08c.
// Presentation and scoped transport are ADE-owned.
export type MemoryJobPipelineAssessment = {
  status?: string
  reasons?: Array<string>
  job_failure_window_hours?: 6
  job_failure_rates?: Array<MemoryJobFailureRate>
}

export type MemoryJobFailureRate = {
  job_type: string
  samples: number
  failed: number
  failure_rate: number
  degraded: boolean
  last_finished_at: string
}

export type MemoryCandidateJudgeHealth = {
  status: string
  pending_unjudged: number
  pending_unsure: number
  pending_deferred: number
  pending_unavailable: number
  judged_24h: number
  oldest_pending_candidate_id: string | null
  judge_backlog_hours: number | null
  last_judged_at: string | null
  effective_threshold?: number | null
}

export type MemoryScoreboardReviewQueue = {
  status: 'healthy' | 'at_risk' | 'degraded'
  degraded: boolean
  within_slo: boolean
  pending: number
  pending_limit: number
  oldest_pending_candidate_id?: string | null
  oldest_pending_at: string | null
  oldest_pending_age_days: number | null
  ttl_days: number
  degraded_after_days: number
  reasons: Array<string>
}

export type MemoryOutcomeComponents = {
  corpus_composition: MemoryCorpusCompositionHealth
  pretool_yield: MemoryPretoolYieldHealth
  agent_use: MemoryAgentUseHealth
  job_failure_rate: MemoryJobFailureHealth
}

export type MemoryCorpusCompositionHealth = {
  status: 'healthy' | 'degraded' | 'disabled'
  observed_at: string
  reasons: Array<string>
  active_items: number
  episodic_handoff_items: number
  recent_items: number
  recent_uninjected_items: number
  actors: Array<MemoryOutcomeActor>
  episodic_handoff_share: number | null
  recent_uninjected_share: number | null
  episodic_handoff_threshold: 0.25
  recent_uninjected_threshold: 0.7
  window_days: 7
}

export type MemoryOutcomeActor = {
  actor_type: string
  active_items: number
  episodic_handoff_items: number
  recent_items: number
  recent_uninjected_items: number
}

export type MemoryPretoolYieldHealth = {
  status: 'healthy' | 'degraded' | 'disabled'
  observed_at: string
  reasons: Array<string>
  samples: number
  with_items: number
  with_items_share: number | null
  minimum_samples: 50
  minimum_with_items_share: 0.1
  window_days: 7
}

export type MemoryAgentUseHealth = {
  status: 'healthy' | 'degraded' | 'disabled'
  observed_at: string
  reasons: Array<string>
  agents: Array<MemoryOutcomeAgentUse>
  window_days: 3
  baseline_window_days: 3
  minimum_sessions: 20
}

export type MemoryOutcomeAgentUse = {
  agent: 'claude' | 'codex'
  sessions: number
  hook_recalls: number
  deliberate_recalls: number
  remembers: number
  prior_deliberate_recalls: number
  sessions_per_day: number
  hook_recalls_per_day: number
  deliberate_recalls_per_day: number
  remembers_per_day: number
}

export type MemoryJobFailureHealth = {
  status: 'healthy' | 'degraded' | 'disabled'
  observed_at: string
  reasons: Array<string>
  window_hours: 6
  minimum_samples: 10
  maximum_failure_rate: 0.25
  jobs: Array<MemoryJobFailureRate>
}

export type MemoryOutcomeScoreboardFields = {
  outcome_health?: MemoryOutcomeHealth
}

export type MemoryOutcomeHealth = {
  components: MemoryOutcomeComponents
  reasons: Array<MemoryOutcomeReason>
}

export type MemoryOutcomeReason = {
  code: string
  component: 'corpus_composition' | 'pretool_yield' | 'agent_use' | 'job_failure_rate'
  message: string
  observed_at: string
}

export type MemoryLiveQuality = {
  measured_event_type: 'memory.mcp.recalled'
  exclusions: {
    synthetic_probes: true
    clients: Array<string>
  }
  rolling: Array<MemoryLiveQualityRollingWindow>
  daily: Array<MemoryLiveQualityDay>
  causal_ab: MemoryLiveQualityCausalAb
  thresholds: MemoryLiveQualityThresholds
  alarms: Array<MemoryPulseReason>
}

export type MemoryLiveQualityRollingWindow = {
  window_days: 1 | 7 | 30
  totals: MemoryLiveQualityStats
  by_client: Array<MemoryLiveQualityStats>
  by_agent: Array<MemoryLiveQualityStats>
}

export type MemoryLiveQualityStats = {
  client?: string
  agent?: string
  recalls: number
  cache_hits: number
  cache_hit_rate: number | null
  recalls_with_items: number
  injected_rate: number | null
  empty_recalls: number
  empty_rate: number | null
  empty_reasons: Array<MemoryLiveQualityEmptyReason>
  degraded_recalls: number
  degraded_share: number | null
  degradation: Array<MemoryLiveQualityDegradation>
  rerank: MemoryLiveQualityRerank
}

export type MemoryLiveQualityEmptyReason = {
  reason: string
  recalls: number
}

export type MemoryLiveQualityDegradation = {
  stage: string
  reason: string
  recalls: number
}

export type MemoryLiveQualityRerank = {
  requested: number
  applied: number
  timed_out: number
  timeout_share: number | null
  latency_samples: number
  latency_p50_ms: number | null
  latency_p95_ms: number | null
  top_change_eligible: number
  top_changed: number
  top_changed_share: number | null
}

export type MemoryLiveQualityDay = {
  day: string
  totals: MemoryLiveQualityStats
  by_client: Array<MemoryLiveQualityStats>
  by_agent: Array<MemoryLiveQualityStats>
}

export type MemoryLiveQualityCausalAb = {
  eval_id: `memeffeval_${string}` | null
  completed_at: string | null
  status: 'completed' | 'no_data'
  no_data_reason: string | null
  conclusion: 'positive' | 'negative' | 'mixed' | 'approximately_zero' | 'no_data'
  min_sessions_per_arm: number
  arms: {
    injected: MemoryLiveQualityCausalArm
    withheld: MemoryLiveQualityCausalArm
  }
  token_savings_ratio: number | null
  explore_savings_ratio: number | null
  pass_rate_lift: number | null
}

export type MemoryLiveQualityCausalArm = {
  sessions: number
  outcome_sessions: number
  token_sessions: number
  effort_sessions: number
  evaluated_sessions: number
  median_tokens: number | null
  median_explore_calls: number | null
  pass_rate: number | null
}

export type MemoryLiveQualityThresholds = {
  rerank_timeout_share: number
  rerank_timeout_min_requested: number
  causal_no_data_min_sessions_per_arm: number
}

export type MemoryPulseReason = {
  candidate_id?: string | null
  code: string
  component: string
  message: string
  observed_at: string | null
}

export type MemoryLiveQualityHealth = {
  status: 'healthy' | 'degraded' | 'disabled'
  reasons: Array<'live_quality:rerank_timeout_share' | 'live_quality:causal_no_data'>
  rerank_1d: MemoryLiveQualityRerank
  causal_status: 'completed' | 'no_data'
  causal_no_data_reason: string | null
  causal_sessions: {
    injected: number
    withheld: number
  }
  thresholds: MemoryLiveQualityThresholds
}

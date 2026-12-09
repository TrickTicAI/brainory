import type { Item } from '../types'
export interface ScoredItem extends Item {
  relevance_score?: number
  semantic_similarity_score?: number
  retrieval_score?: number
  rerank_score?: number
}
export interface RecallInput {
  query: string
  limit: number
  token_budget: number
  as_of: string
  workspace_id: string
  relevance_threshold?: number
}
export interface RecallResult {
  query: string
  items: ScoredItem[]
  rejected: ScoredItem[]
  retriever_mode: string
  semantic_available: boolean
  relevance_threshold: number
  empty_reason?: string
  rerank?: { applied: boolean; model?: string; skipped_reason?: string; latency_ms: number }
  omissions?: { reason: string; evidence_id?: string }[]
  provenance?: { retrieval_version?: string; model?: string; space?: string; snapshot?: string }
  effective_token_budget?: number
}
export interface RecallCase {
  id: string
  revision: string | number
  query: string
  expected: { evidence: { id: string; revision: string }[]; abstention: boolean; reason: string }
  settings: Omit<RecallInput, 'query'>
  allowed_actions?: string[]
  needs_review?: boolean
}
export interface Replay {
  id: string
  revision: string | number
  status: string
  fidelity: 'exact' | 'approximate' | 'unavailable'
  substitutions?: string[]
  reason?: string
  result?: RecallResult
  latency_ms?: number
  cost?: { amount?: number; currency?: string; status: string }
  allowed_actions?: string[]
}

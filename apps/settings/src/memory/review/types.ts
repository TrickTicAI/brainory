import type { Detail, Item, Source } from '../types'
export interface Candidate extends Omit<Item, 'pinned' | 'tags'> {
  tags: unknown
  review_reason?: string | null
  judge_verdict?: string | null
  judge_rationale?: string | null
  owner_escalation_class?: string | null
  metadata?: {
    distill_quality_judge?: { score?: number; policy_reason?: string }
    review_policy?: string
    promotion_policy?: string
    queue_disposition?: {
      terminal?: boolean
      reason?: string
      decision?: string
    }
  }
}
export interface CandidateDetail {
  candidate: Candidate
  sources: Source[]
  reviews: Detail['reviews']
  original?: Detail
  conflicts?: { item_id: string; reason: string; title?: string }[]
  promoted_item_id?: string
}
export interface Approval {
  id: string
  revision?: string | number
  allowed_actions?: string[]
  status: 'pending' | 'approved' | 'executed' | 'rejected' | 'revoked' | 'expired' | 'stale'
  requesting_agent_label: string
  requesting_agent_token_id: string
  candidate_count: number
  batch_digest: string
  expires_at: string
  requested_at: string
  decision_note?: string | null
  stale_reason?: string | null
  approved_by_user_id?: string | null
  fencing_token: number
  candidates: {
    candidate_id: string
    snapshot_digest: string
    low_quality: boolean
    snapshot: {
      candidate: Candidate | (Omit<Candidate, 'scope'> & { scope_type: string; scope_id: string })
      sources: (Source | (Omit<Source, 'type'> & { source_type: string }))[]
    }
  }[]
  delegation?: {
    id: string
    action: string
    status: string
    batch_digest: string
    expires_at: string
    approved_by_user_id: string
    approval_channel: string
  } | null
  receipt?: {
    id: string
    batch_digest: string
    executed_at: string
    executed_by_actor_id: string
    promoted_candidate_ids: string[]
    promoted_item_ids: string[]
  } | null
}
export interface ScopePreview {
  id: string
  digest: string
  expected_revision: string | number
  expires_at: string
  target_scope: { type: string; id: string }
  affected_ids: string[]
  impact: string
}

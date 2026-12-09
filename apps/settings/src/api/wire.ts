/**
 * The service's replies exactly as it sends them. Sign-in is
 * docs/specs/memory-settings-signin.md; everything else is the account
 * settings API (docs/specs/memory-settings-api.md, contract
 * `tricktic.memory.settings.v1`, Rust types in `memory_protocol::memory::settings`).
 * Only `client.ts` and the test backend read these; pages use `types.ts`.
 */
import type { Role } from './types'

export interface WireSession { signed_in: boolean; setup_required?: boolean; expires_at?: number; embedded?: boolean; manage_models?: boolean }

/** Every refusal: sign-in adds `retryable`, the settings API does not. */
export interface WireRefusal { code: string; message: string; request_id: string; retryable?: boolean }

export interface WireModelRef { choice: string; provider: string; model: string; name: string | null }

export interface WirePrice { input_microusd_per_million_tokens: number; output_microusd_per_million_tokens: number }

export type WireDraftState = 'untested' | 'passed' | 'failed' | 'expired'

export interface WireDraft {
  choice: string
  model: WireModelRef | null
  state: WireDraftState
  tested_at: string | null
  expires_at: string | null
  reason: string | null
}

export interface WireRoleStatus {
  role: Role
  title: string
  summary: string
  jobs: string[]
  revision: number
  model: WireModelRef | null
  mixed: boolean
  account: string | null
  flat_rate: boolean
  state: 'working' | 'failing' | 'off'
  reason: string | null
  last_success: string | null
  calls_today: number
  failed_today: number
  metered_microusd_today: number
  draft: WireDraft | null
  projects: { total: number; following: number }
}

export interface WireChoice {
  id: string
  provider: string
  model: string
  name: string | null
  price: WirePrice | null
  account: string | null
  account_connected: boolean
  policy_allowed: boolean
  /** Why, in the service's sentence, when `policy_allowed` is false. */
  policy_reason: string | null
  placement: string
  flat_rate: boolean
  current: boolean
}

export interface WireRoleDetail { contract: string; role: WireRoleStatus; choices: WireChoice[] }
export interface WireRoleTest { contract: string; verified: boolean; message: string; checks: { job: string; verified: boolean; state: string }[]; role: WireRoleStatus }
export interface WireRoleChange { contract: string; message: string; role: WireRoleStatus; index: WireIndex | null }

export type WireConnection = 'api_key' | 'setup_token' | 'device_login'

export interface WireBackgroundPause { until: string; reset_known: boolean; waiting: number }

export interface WireAccount {
  provider: string
  title: string
  connection: WireConnection
  connected: boolean
  sign_in_again: boolean
  verified: boolean
  revision: number
  verified_at: string | null
  replaced_at: string | null
  used_by: Role[]
  background_pause?: WireBackgroundPause | null
}

export interface WireAccounts { contract: string; accounts: WireAccount[] }

export interface WireAccountChange {
  contract: string
  changed: boolean
  tested: 'passed' | 'failed' | 'skipped'
  message: string
  next_action: string | null
  account: WireAccount
}

/** One device sign-in. The link and code are sent only while it is pending. */
export interface WireLogin {
  state: 'none' | 'pending' | 'approved' | 'expired' | 'failed'
  id: string | null
  verification_url: string | null
  user_code: string | null
  expires_at: string | null
  /** The provider shows the owner a code to paste back (Claude). Sent only when true. */
  needs_code?: boolean
  message: string
}

export interface WireAccountLogin { contract: string; account: WireAccount; login: WireLogin }

export interface WireIndex {
  state: 'idle' | 'running' | 'ready' | 'failed' | 'cancelled'
  revision: number
  model: WireModelRef | null
  started_at: string | null
  finished_at: string | null
  projects: { total: number; ready: number; indexing: number; waiting: number; blocked: number; failed: number }
  memories: { total: number; indexed: number }
  problems: { project: string; state: string; reason: string | null }[]
  message: string
}

export interface WireIndexView { contract: string; index: WireIndex }

export type WireSwitch = 'on' | 'off' | 'mixed'
export interface WireWorker { revision: number; models: WireSwitch; cloud: WireSwitch; projects: { total: number; models_on: number; cloud_on: number } }
export interface WireWorkerView { contract: string; worker: WireWorker; message: string }

export interface WireOverview {
  contract: string
  roles: WireRoleStatus[]
  accounts: WireAccount[]
  worker: WireWorker
  index: WireIndex
  setup: { account_connected: boolean; models_chosen: boolean; working: boolean }
}

export interface WireUsageRow {
  day: string
  role: Role | 'other'
  calls: number
  failed: number
  concurrency_refusals?: number
  hourly_refusals?: number
  spend_refusals?: number
  metered_microusd: number
  flat_rate_calls: number
  unknown_cost_calls: number
}

export interface WireUsage { contract: string; days: number; time_zone: string; rows: WireUsageRow[] }

export interface WireHistoryEntry {
  id: number
  kind: string
  subject: string
  action: string
  detail: Record<string, unknown>
  actor: { id: string; kind: string }
  changed_at: string
}

export interface WireHistory { contract: string; items: WireHistoryEntry[]; partial: boolean; limit: number; next_cursor: number | null }

/** EX-39: the first-run guide (docs/specs/memory-settings-signin.md). Times are seconds since 1970. */
export interface WireInstallCheck { database: 'ready' | 'needs_update' | 'unavailable'; account: boolean; guide: boolean }
export interface WireFirstRun {
  finished: boolean
  database: { state: 'ready' | 'needs_update' | 'unchecked'; applied: number | null; total: number | null }
  address: {
    state: 'todo' | 'waiting' | 'done' | 'failed'; mode: 'local' | 'address' | 'certificate' | null
    site_origin: string | null; agent_origin: string | null; site_port: number | null; agent_port: number | null
    certificate: { expires_at: number | null; days_left: number | null; expires_soon: boolean } | null
    problem: string | null; here: boolean; default_site_port: number; default_agent_port: number
  }
  agent: { state: 'todo' | 'waiting' | 'connected' | 'failed'; agents: string[]; failed: string[]; code_expires_at: number | null; remote: boolean }
  install?: { command: string; expires_at: number; remote: boolean }
}

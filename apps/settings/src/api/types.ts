/**
 * What the pages work with. Everything here comes from a reply of the service
 * (`wire.ts`); `client.ts` only renames, groups and converts units. The API is
 * described in docs/specs/settings-ui-api.md.
 */

export type Role = 'search' | 'ranking' | 'writer' | 'judge'
export const ROLES: readonly Role[] = ['search', 'ranking', 'writer', 'judge']

/** How an account is connected, as the service says: a pasted key, a pasted setup token, or a link and code approved in the browser. */
export type ConnectionKind = 'api_key' | 'setup_token' | 'device_login'

export type SessionState = 'setup_required' | 'signed_out' | 'signed_in'
export interface Session {
  state: SessionState
  /** Shown inside the ADE's Memory window, signed in by the ADE. */
  embedded?: boolean
  /** Embedded only: whether the ADE's standing may change accounts and models. */
  manageModels?: boolean
}

export interface ModelRef {
  /** The service's ID for this choice; sent back to pick it. */
  choice: string
  /** The provider's own name for the model, or its ID when the provider lists no name. */
  name: string
}

export interface AccountRef { provider: string; name: string }

export interface Usage {
  calls: number
  failures: number
  limit_refusals?: number
  /** Metered cost in US dollars; null when every call was on a flat subscription. */
  cost_usd: number | null
}

export interface RoleStatus {
  role: Role
  state: 'working' | 'failing' | 'off'
  model?: ModelRef
  /** The role's jobs are on different models (set outside this site); applying a choice makes them one. */
  mixed: boolean
  account?: AccountRef
  /** Why the role is failing, as the service's own sentence. */
  reason?: string
  /** Where the fix is: the account has no key, or another model must be chosen. */
  fix?: 'account' | 'model'
  last_success_at?: string
  today: Usage
  /** How many projects there are, and how many already use this role's choice. */
  projects: { total: number; following: number }
}

export interface Reindex {
  state: 'idle' | 'running' | 'ready' | 'failed' | 'cancelled'
  model?: ModelRef
  projects: { total: number; ready: number; indexing: number; waiting: number; blocked: number; failed: number }
  memories: { total: number; indexed: number }
  /** Projects that are blocked or failed, with the service's reason. */
  problems: { project: string; state: string; reason?: string }[]
}

export type Switch = 'on' | 'off' | 'mixed'

/** Whether background jobs may call models, across the account's projects. */
export interface Worker { models: Switch; projects: { total: number; on: number } }

export interface Overview {
  roles: RoleStatus[]
  setup: { account_connected: boolean; models_chosen: boolean; working: boolean }
  reindex: Reindex
  worker: Worker
  accounts: Account[]
}

export interface Account {
  provider: string
  name: string
  kind: ConnectionKind
  /** `unchecked`: a key is saved but no live test has passed with it yet. `sign_in_again`: the provider ended a device sign-in. */
  state: 'not_connected' | 'connected' | 'unchecked' | 'sign_in_again'
  saved_at?: string
  checked_at?: string
  used_by: Role[]
  background_pause?: { until: string; reset_known: boolean; waiting: number }
}

/** The answer to connect, replace, test or remove. */
export interface AccountResult {
  /** False when a failed test left the saved key as it was. */
  changed: boolean
  tested: 'passed' | 'failed' | 'skipped'
  /** The service's own sentence, and what to do next when there is something to do. */
  message: string
  next?: string
  account: Account
}

/** A device sign-in: the owner opens the link and enters the code; the page asks until it is approved. */
export interface DeviceLogin {
  /** `none`: nothing is waiting (it was cancelled, or the service restarted). */
  state: 'none' | 'pending' | 'approved' | 'expired' | 'failed'
  verification_url?: string
  user_code?: string
  expires_at?: string
  /** The provider shows a code to paste back here (Claude), instead of one shown here to enter there (Codex). */
  needs_code?: boolean
  account: Account
}

export interface ModelChoice extends ModelRef {
  /** US dollars per million tokens in and out; absent on a subscription or when the provider lists no price. */
  price?: { input_usd: number; output_usd: number }
  /** False only when the model rules would still refuse the model after a test; testing a model allows it. */
  allowed: boolean
  /** The service's sentence for why, when `allowed` is false. */
  refused?: string
}

/** The models one account offers for a role. `provider` is absent for a model that needs no key. */
export interface AccountChoices {
  provider?: string
  name: string
  connected: boolean
  flat_rate: boolean
  models: ModelChoice[]
}

export interface RoleDraft {
  /** A choice ID, or `off`. */
  choice: string
  model?: ModelRef
  /** `expired`: it passed, but more than fifteen minutes ago. */
  state: 'untested' | 'passed' | 'failed' | 'expired'
  tested_at?: string
  reason?: string
}

export interface RoleConfig {
  role: Role
  status: RoleStatus
  /** What every project uses now. */
  applied?: ModelRef & { provider?: string }
  /** The choice being tried out; applying needs `draft.state === 'passed'`. */
  draft?: RoleDraft
  choices: AccountChoices[]
}

/** A draft, test or apply: the role afterwards and the service's sentence about it. */
export interface RoleResult { config: RoleConfig; message: string; reindex?: Reindex }

export interface UsageRow { limit_refusals: number; date: string; role: Role | 'other'; calls: number; failures: number; cost_usd: number | null; unknown_cost_calls: number }
export interface UsageReport { days: number; rows: UsageRow[] }

export interface HistoryEntry {
  id: number
  at: string
  /** `owner`: this site or an agent acting for the owner. */
  actor: string
  /** `account`, `model`, `index` or `worker`. */
  kind: string
  /** The account's ID, the role, or `all`. */
  subject: string
  /** The account's name, when the change is to an account or names one. */
  account?: string
  action: string
  /** The model's ID, when the change names one. */
  model?: string
  cliPolicy?: CliPolicy
  cliVersion?: string
  /** A release check's rate limit: its stated reset, or null when none was given. */
  rateLimitedUntil?: string | null
}

export interface HistoryPage { entries: HistoryEntry[]; older?: number }

/** Before sign-in: whether the install is ready for its first password, and whether its first-run guide is still ahead. */
export interface InstallCheck { database: 'ready' | 'needs_update' | 'unavailable'; account: boolean; guide: boolean }

/** How the owner reaches this install from other devices. `waiting`: saved, and done once the owner signs in through the new address. */
export interface AddressStep {
  state: 'todo' | 'waiting' | 'done' | 'failed'
  mode?: 'local' | 'address' | 'certificate'
  site_origin?: string
  agent_origin?: string
  site_port?: number
  agent_port?: number
  /** Certificate mode: when the installed certificate runs out. */
  certificate?: { expires_at?: string; days_left?: number; expires_soon: boolean }
  /** Why the installed certificate is not being served, as the service's code. */
  problem?: string
  /** This page was opened through the new address. */
  here: boolean
  defaults: { site_port: number; agent_port: number }
}

/** The first coding agent. `agents` and `failed` are the installer's own names (`claude`, `codex`, ...). */
export interface AgentStep {
  state: 'todo' | 'waiting' | 'connected' | 'failed'
  agents: string[]
  failed: string[]
  code_expires_at?: string
  /** An HTTPS address exists that agents on other computers can use. */
  remote: boolean
}

/** A copyable install step. Its one-time code is shown once and never again. */
export interface InstallStep { command: string; expires_at: string; remote: boolean }

/** The first-run guide's steps that the accounts and models pages do not already cover. */
export interface FirstRun {
  finished: boolean
  /** `unchecked`: the database answers, but this install's database sign-in may not read its update history. */
  database: { state: 'ready' | 'needs_update' | 'unchecked'; applied?: number; total?: number }
  address: AddressStep
  agent: AgentStep
  install?: InstallStep
}

export type AddressChange =
  | { mode: 'local' }
  | { mode: 'address'; site_origin: string; agent_origin?: string }
  | { mode: 'certificate'; host: string; site_port?: number; agent_port?: number; certificate: string; private_key: string }

export type CliPolicy = { mode: 'follow_latest' } | { mode: 'stay'; version: string }
export interface CliStatus {
  managed: boolean
  policy: CliPolicy
  revision: number
  in_use: string | null
  last_check: string | null
  next_check?: string | null
  check_outcome?: string | null
  candidate: string | null
  reason: string | null
  refused: boolean
}

export interface BackgroundFallback {
  contract: 'memory.background-fallback.v1'
  revision: number
  configurations: { surface: string; enabled: boolean; applicable?: boolean; reason?: string; state: 'disabled' | 'primary_changed' | 'waiting' | 'backup' | 'primary'; primary: { model: string }; backup: { model: string } }[]
  attempts: { id: string; provider: string; model: string; state: string; routing: { position: number; reason?: string } | null; failure: { class: string } | null; at: string }[]
}

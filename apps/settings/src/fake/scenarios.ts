import { ROLES, type Role } from '../api/types'
import type { WireDraftState, WireHistoryEntry, WireIndex, WireLogin, WireUsageRow } from '../api/wire'
import { ACCOUNT_TITLES, BASIC_ACCOUNTS, CATALOG, CODEX, catalogModel, choiceOf } from './catalog'

/** Starting states for the tests: one for every state a page can show. */
export const SCENARIOS = {
  'first-run': 'First visit: no password yet',
  'signed-out': 'Signed out',
  locked: 'Signed out, too many wrong passwords',
  empty: 'Signed in, nothing connected',
  connected: 'Account connected, no models chosen',
  working: 'Everything working',
  failing: 'Judge failing on a removed key, Ranking off',
  reindexing: 'Search model changing, re-index running',
  'background-off': 'Background work off, re-index blocked',
  'not-allowed': 'Model rules closed the address of OpenRouter writing models',
  released: 'A build for other people (no Claude subscription)',
  'every-account': 'An install that also offers Codex; the vendor keys and Codex not connected yet',
  'codex-signed-out': 'Writer on Codex, and Codex signed this install out',
  unreachable: 'Memory service not answering',
  'not-prepared': 'A new install before "memory-service first-run": no owner yet',
  'new-install': 'A new install, prepared: no password yet and the first-run guide ahead',
} as const

export type ScenarioName = keyof typeof SCENARIOS

export const SAMPLE_PASSWORD = 'correct horse battery'
export const SAMPLE_SETUP_CODE = 'ABCDE-FGHJK-LMNPQ-RSTUV-WXYZ2'
/** The first-run guide's stand-ins: the one name the sample certificate is for, and what the pair looks like. */
export const SAMPLE_HOST = 'memory.example.com'
export const SAMPLE_CERTIFICATE = '-----BEGIN CERTIFICATE-----\nc2FtcGxl\n-----END CERTIFICATE-----\n'
export const SAMPLE_CERTIFICATE_KEY = '-----BEGIN PRIVATE KEY-----\nc2FtcGxl\n-----END PRIVATE KEY-----\n'
export const SAMPLE_INSTALL_CODE = 'QRSTU-VWXYZ-23456-ABCDE-FGHJK'

/** The first-run guide as the service holds it (EX-39). */
export interface FakeSetup {
  finished: boolean
  /** What the page learns before sign-in. */
  database: 'ready' | 'needs_update' | 'unavailable'
  account: boolean
  /** Schema updates not applied yet, and whether the database sign-in may apply them. */
  pending: number
  updateRefused: boolean
  /** The database sign-in may not read the update history (the schema belongs to a separate role). */
  historyHidden?: boolean
  address?: {
    mode: 'local' | 'address' | 'certificate'; site_origin?: string; agent_origin?: string; site_port?: number; agent_port?: number
    verified: boolean; expires?: number; problem?: string
  }
  /** The newest install step, and what its installer reported. A test sets `report` as the installer would. */
  install?: { expires: number; used: boolean; report?: { healthy: boolean; agents: string[]; failed: string[] } }
  /** Ports something else on the computer holds. */
  busyPorts: number[]
}

export interface FakeRole {
  revision: number
  /** The choice in use in every project. */
  applied?: string
  draft?: { choice: string; state: WireDraftState; testedAt?: number; reason?: string }
  /** The newest call failed, with the service's sentence about it. */
  failing?: string
  lastSuccess?: string
  /** Projects that have picked the applied choice up. */
  following: number
}

export interface FakeAccount {
  backgroundPause?: { until: string; reset_known: boolean; waiting: number }
  connected: boolean
  verified: boolean
  revision: number
  replacedAt?: string
  verifiedAt?: string
  /** The provider refuses the saved key. */
  refused?: boolean
  /** The provider ended a device sign-in. */
  lost?: boolean
}

/** The device sign-in in progress. A test sets `outcome` to play the owner approving, or the code running out. */
export interface FakeLogin {
  id: string
  state: WireLogin['state']
  outcome?: 'approved' | 'expired' | 'failed'
}

export interface FakeState {
  password?: string
  signedIn: boolean
  wrongPasswords: number
  lockedUntil?: number
  /** Account IDs this install offers, in the order the service lists them. */
  offered: string[]
  /** Choices the model rules would still refuse after a test. */
  notAllowed: string[]
  accounts: Record<string, FakeAccount>
  roles: Record<Role, FakeRole>
  login?: FakeLogin
  /** The Claude sign-in in progress: a link here, a code pasted back. */
  claudeLogin?: FakeLogin & { reason?: string }
  /** How many sign-ins were started. */
  logins: number
  projects: number
  index: WireIndex
  worker: { on: number; revision: number }
  usage: WireUsageRow[]
  history: WireHistoryEntry[]
  /** Every request fails as if the service were down. */
  unreachable: boolean
  nextId: number
  setup: FakeSetup
}

const MINUTE = 60_000
const HOUR = 60 * MINUTE
const DAY = 24 * HOUR
const OWNER = '6f9135f6-3d10-4f8c-9359-6ce0b94c5817'
const AGENT = '0d2a7c1e-55b0-4c6f-9a41-2f6f1f0f6c11'

const iso = (time: number) => new Date(time).toISOString()

export function idleIndex(): WireIndex {
  return {
    state: 'idle', revision: 0, model: null, started_at: null, finished_at: null,
    projects: { total: 0, ready: 0, indexing: 0, waiting: 0, blocked: 0, failed: 0 }, memories: { total: 0, indexed: 0 }, problems: [],
    message: 'No account-wide re-index has run. Changing the Search model starts one.',
  }
}

/** Thirty days of steady, made-up traffic; no randomness, so tests repeat. */
function sampleUsage(now: number, roles: Record<Role, FakeRole>): WireUsageRow[] {
  const base: Record<Role, { calls: number; microusd: number }> = {
    search: { calls: 420, microusd: 400 }, ranking: { calls: 380, microusd: 200 }, writer: { calls: 46, microusd: 6_000 }, judge: { calls: 31, microusd: 11_000 },
  }
  const rows: WireUsageRow[] = []
  for (let index = 0; index < 30; index += 1) {
    ROLES.forEach((role, roleIndex) => {
      const applied = roles[role].applied && catalogModel(roles[role].applied)
      if (!applied) return
      const wave = ((index * 7 + roleIndex * 3) % 11) / 10
      const calls = Math.round(base[role].calls * (0.7 + wave * 0.6) * (index === 0 ? 0.4 : 1))
      const failed = roles[role].failing && index === 0 ? Math.max(3, Math.round(calls * 0.6)) : (index + roleIndex) % 9 === 0 ? 1 : 0
      rows.push({
        day: iso(now - index * DAY).slice(0, 10), role, calls, failed,
        metered_microusd: applied.flat_rate ? 0 : calls * base[role].microusd,
        flat_rate_calls: applied.flat_rate ? calls : 0, unknown_cost_calls: 0,
      })
    })
  }
  return rows
}

function sampleHistory(now: number): WireHistoryEntry[] {
  const entry = (id: number, ago: number, actor: 'owner' | 'agent', kind: string, subject: string, action: string, detail: Record<string, unknown>): WireHistoryEntry => ({
    id, kind, subject, action, detail, actor: { id: actor === 'owner' ? OWNER : AGENT, kind: actor }, changed_at: iso(now - ago),
  })
  return [
    entry(7, 2 * DAY, 'owner', 'model', 'judge', 'applied', { model: 'claude-sonnet-5-5', previous: [], provider: 'claude-subscription' }),
    entry(6, 2 * DAY + 4 * MINUTE, 'owner', 'account', 'claude-subscription', 'replaced', { revision: 2, tested: true }),
    entry(5, 4 * DAY, 'owner', 'model', 'writer', 'applied', { model: 'anthropic/claude-haiku-4.5', previous: [], provider: 'openrouter-generation' }),
    entry(4, 8 * DAY, 'agent', 'worker', 'all', 'opened', { models: true, cloud: true, projects_changed: 7, limited: false }),
    entry(3, 8 * DAY + MINUTE, 'agent', 'model', 'ranking', 'applied', { model: 'voyageai/rerank-3', previous: [], provider: 'openrouter-voyage-rerank' }),
    entry(2, 8 * DAY + 2 * MINUTE, 'agent', 'model', 'search', 'applied', { model: 'voyageai/voyage-4-large', previous: [], provider: 'openrouter-voyage' }),
    entry(1, 8 * DAY + 9 * MINUTE, 'agent', 'account', 'openrouter', 'connected', { revision: 1, tested: false }),
  ]
}

export function scenarioState(name: ScenarioName, now: number): FakeState {
  const state: FakeState = {
    password: SAMPLE_PASSWORD, signedIn: true, wrongPasswords: 0, offered: [...BASIC_ACCOUNTS], notAllowed: [], logins: 0,
    accounts: Object.fromEntries(Object.keys(ACCOUNT_TITLES).map(provider => [provider, { connected: false, verified: false, revision: 0 }])),
    roles: Object.fromEntries(ROLES.map(role => [role, { revision: 1, following: 0 }])) as Record<Role, FakeRole>,
    projects: 7, index: idleIndex(), worker: { on: 7, revision: 7 },
    usage: [], history: [], unreachable: false, nextId: 100,
    // Every install that existed before the guide starts with it finished.
    setup: { finished: true, database: 'ready', account: true, pending: 0, updateRefused: false, busyPorts: [] },
  }
  const connect = (provider: string, daysAgo: number, verified = true) => {
    state.accounts[provider] = { connected: true, verified, revision: 1, replacedAt: iso(now - daysAgo * DAY), verifiedAt: verified ? iso(now - daysAgo * DAY) : undefined }
  }
  const use = (role: Role, model: string, lastSuccess: number) => {
    state.roles[role] = { revision: 3, applied: choiceOf(model), lastSuccess: iso(now - lastSuccess), following: state.projects }
  }
  const everythingWorking = () => {
    connect('openrouter', 8)
    connect('claude-subscription', 2)
    use('search', 'voyageai/voyage-4-large', 2 * MINUTE)
    use('ranking', 'voyageai/rerank-3', 2 * MINUTE)
    use('writer', 'anthropic/claude-haiku-4.5', 14 * MINUTE)
    use('judge', 'claude-sonnet-5-5', 31 * MINUTE)
    state.history = sampleHistory(now)
  }

  switch (name) {
    case 'first-run':
      state.password = undefined
      state.signedIn = false
      break
    case 'signed-out':
      everythingWorking()
      state.signedIn = false
      break
    case 'locked':
      everythingWorking()
      state.signedIn = false
      state.wrongPasswords = 5
      state.lockedUntil = now + 5 * MINUTE
      break
    case 'empty':
      break
    case 'connected':
      connect('openrouter', 0, false)
      state.history = [sampleHistory(now)[6]]
      break
    case 'working':
      everythingWorking()
      break
    case 'failing':
      everythingWorking()
      // The Claude key was removed: Judge keeps its model and says why it fails.
      state.accounts['claude-subscription'] = { connected: false, verified: false, revision: 2, replacedAt: iso(now - 3 * HOUR) }
      state.roles.judge.lastSuccess = iso(now - 3 * HOUR - 20 * MINUTE)
      state.roles.ranking = { revision: 1, following: 0 }
      break
    case 'reindexing':
    case 'background-off': {
      everythingWorking()
      const blocked = name === 'background-off'
      const model = catalogModel(state.roles.search.applied!)!
      if (blocked) state.worker = { on: 0, revision: 0 }
      state.index = {
        state: 'running', revision: 1, model: { choice: model.id, provider: model.provider, model: model.model, name: model.name },
        started_at: iso(now - 6 * MINUTE), finished_at: null,
        projects: blocked ? { total: 7, ready: 0, indexing: 0, waiting: 0, blocked: 7, failed: 0 } : { total: 7, ready: 2, indexing: 3, waiting: 2, blocked: 0, failed: 0 },
        memories: blocked ? { total: 0, indexed: 0 } : { total: 5812, indexed: 1240 },
        problems: blocked ? ['Global memory', 'example-project'].map(project => ({ project, state: 'blocked', reason: 'Background model access is off for this project.' })) : [],
        message: "Re-indexing. Search keeps using each project's old index until its new one is complete.",
      }
      break
    }
    case 'not-allowed':
      connect('openrouter', 1)
      state.notAllowed = CATALOG.filter(entry => entry.provider === 'openrouter-generation').map(entry => entry.id)
      break
    case 'released':
      everythingWorking()
      state.offered = state.offered.filter(provider => provider !== 'claude-subscription')
      delete state.accounts['claude-subscription']
      use('judge', 'google/gemini-2.5-flash', 31 * MINUTE)
      break
    case 'every-account':
      everythingWorking()
      state.offered = Object.keys(ACCOUNT_TITLES)
      break
    case 'codex-signed-out':
      everythingWorking()
      state.offered = Object.keys(ACCOUNT_TITLES)
      connect(CODEX, 9)
      state.accounts[CODEX].lost = true
      state.accounts[CODEX].verified = false
      use('writer', 'gpt-6-sol', 3 * HOUR)
      break
    case 'unreachable':
      everythingWorking()
      state.unreachable = true
      break
    case 'not-prepared':
    case 'new-install':
      // A build for other people on an empty database: no Claude subscription,
      // global memory only, background work not switched on yet.
      state.password = undefined
      state.signedIn = false
      state.offered = Object.keys(ACCOUNT_TITLES).filter(provider => provider !== 'claude-subscription')
      delete state.accounts['claude-subscription']
      state.projects = 1
      state.worker = { on: 0, revision: 0 }
      state.setup = { ...state.setup, finished: false, account: name === 'new-install' }
      break
  }
  state.usage = sampleUsage(now, state.roles)
  return state
}

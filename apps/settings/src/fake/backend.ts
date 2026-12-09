import { API_BASE, type Transport } from '../api/client'
import { ROLES, type BackgroundFallback, type CliStatus, type Role } from '../api/types'
import type {
  WireAccount, WireAccountChange, WireAccountLogin, WireChoice, WireDraft, WireHistory, WireIndex, WireLogin, WireModelRef, WireOverview, WireRoleChange,
  WireFirstRun, WireInstallCheck, WireRoleDetail, WireRoleStatus, WireRoleTest, WireSession, WireUsage, WireWorker, WireWorkerView,
} from '../api/wire'
import { ACCOUNT_TITLES, CATALOG, CODEX, FAILING_CHOICE, KEY_CHECKED, catalogModel, type CatalogModel } from './catalog'
import { SAMPLE_HOST, SAMPLE_INSTALL_CODE, SAMPLE_SETUP_CODE, scenarioState, type FakeState, type ScenarioName } from './scenarios'

/**
 * The settings site's API in memory, for tests only: the same routes, replies
 * and refusals as the service (docs/specs/settings-ui-api.md), behind the
 * `fetch` shape the client uses. A test in `backend.test.ts` holds its replies
 * to the published examples of the real contract. The built site never
 * includes this file.
 */
export interface FakeBackend {
  transport: Transport
  state: FakeState
  /** Every request seen, oldest first, for tests that check what was (not) sent. */
  requests: { method: string; path: string; body?: unknown; revision?: string }[]
}

export interface FakeOptions {
  scenario?: ScenarioName
  now?: () => number
  /** History entries per page; the service sends a hundred. */
  pageSize?: number
}

const CONTRACT = 'tricktic.memory.settings.v1'
const OWNER = '6f9135f6-3d10-4f8c-9359-6ce0b94c5817'
const TEST_MINUTES = 15
const ROLE_TITLES: Record<Role, { title: string; summary: string; jobs: string[] }> = {
  search: { title: 'Search model', summary: 'Finds memories by meaning.', jobs: ['memory.embedding'] },
  ranking: { title: 'Ranking model', summary: 'Orders what was found.', jobs: ['memory.rerank'] },
  writer: { title: 'Writer', summary: 'Turns session notes into memories.', jobs: ['Useful fact extraction', 'Cross-memory reflection', 'Entity extraction'] },
  judge: { title: 'Judge', summary: 'Decides what is kept and grades whether memory helped.', jobs: ['Recalled memory usefulness', 'Candidate quality review', 'Reflection quality review', 'Correction evidence review', 'Independent promotion audit'] },
}

class Refusal extends Error {
  constructor(readonly status: number, readonly code: string, readonly retryAfterSeconds?: number) { super(code) }
}
const conflict = () => new Refusal(409, 'revision_conflict')
const notFound = () => new Refusal(404, 'not_found')

export function createFakeBackend(options: FakeOptions = {}): FakeBackend {
  const now = options.now ?? (() => Date.now())
  const pageSize = options.pageSize ?? 100
  const state = scenarioState(options.scenario ?? 'working', now())
  const requests: FakeBackend['requests'] = []
  const answered = new Map<string, unknown>()
  const clis = new Map<string, CliStatus>()
  const fallbacks = new Map<Role, BackgroundFallback>()
  const iso = (time = now()) => new Date(time).toISOString()

  const record = (kind: string, subject: string, action: string, detail: Record<string, unknown>) => {
    state.history.unshift({ id: state.nextId++, kind, subject, action, detail, actor: { id: OWNER, kind: 'owner' }, changed_at: iso() })
  }
  const modelRef = (entry: CatalogModel): WireModelRef => ({ choice: entry.id, provider: entry.provider, model: entry.model, name: entry.name })
  const allowed = (entry: CatalogModel) => !state.notAllowed.includes(entry.id)
  const REFUSED = "This memory's model rules closed the address this model is called at. Reopen it in the memory budget."
  /** A vendor's models are its key's own list, so they exist only once that key is connected. */
  const offers = (entry: CatalogModel) => state.offered.includes(entry.account) && (!KEY_CHECKED.includes(entry.account) || state.accounts[entry.account].connected)

  function account(provider: string): WireAccount {
    const saved = state.accounts[provider]
    return {
      provider, title: ACCOUNT_TITLES[provider] ?? provider,
      background_pause: saved.backgroundPause,
      connection: provider === CODEX ? 'device_login' : provider === 'claude-subscription' ? 'setup_token' : 'api_key',
      connected: saved.connected, sign_in_again: saved.connected && !!saved.lost, verified: saved.connected && saved.verified,
      revision: saved.revision, verified_at: saved.connected && saved.verified ? saved.verifiedAt ?? null : null, replaced_at: saved.replacedAt ?? null,
      used_by: ROLES.filter(role => catalogModel(state.roles[role].applied ?? '')?.account === provider),
    }
  }
  const accounts = () => state.offered.map(account)

  /** The sign-in as the service reports it. An outcome a test set is applied on the next read, as an approval arrives between two reads. */
  const CLAUDE = 'claude-subscription'
  /** The Claude sign-in: a link to open, then the code Claude shows is pasted back here. */
  function claudeLogin(): WireAccountLogin {
    const attempt = state.claudeLogin
    const pending = attempt?.state === 'pending'
    const view: WireLogin = !attempt
      ? { state: 'none', id: null, verification_url: null, user_code: null, expires_at: null, message: 'No sign-in is in progress.' }
      : {
        state: attempt.state, id: attempt.id,
        verification_url: pending ? 'https://claude.com/cai/oauth/authorize?code=true&client_id=synthetic&state=synthetic' : null, user_code: null,
        expires_at: pending ? iso(now() + 15 * 60_000) : null, ...(pending ? { needs_code: true } : {}),
        message: pending ? 'Open the link, sign in to Claude and paste the code it shows.'
          : attempt.state === 'approved' ? 'Claude is connected.'
            : attempt.reason === 'code_refused' ? 'Claude did not accept that code. Start again and paste the newest code.' : 'Claude did not complete the sign-in. Start again.',
      }
    return { contract: CONTRACT, account: account(CLAUDE), login: view }
  }
  function login(): WireAccountLogin {
    const attempt = state.login
    if (attempt?.state === 'pending' && attempt.outcome) {
      attempt.state = attempt.outcome
      if (attempt.outcome === 'approved') {
        const revision = state.accounts[CODEX].revision + 1
        state.accounts[CODEX] = { connected: true, verified: true, revision, replacedAt: iso(), verifiedAt: iso() }
        record('account', CODEX, 'signed_in', { revision })
      }
    }
    const pending = attempt?.state === 'pending'
    const view: WireLogin = !attempt
      ? { state: 'none', id: null, verification_url: null, user_code: null, expires_at: null, message: 'No sign-in is in progress.' }
      : {
        state: attempt.state, id: attempt.id,
        verification_url: pending ? 'https://auth.openai.com/codex/device' : null, user_code: pending ? `ABCD-${12344 + state.logins}` : null,
        expires_at: pending ? iso(now() + 15 * 60_000) : null,
        message: pending ? 'Open the link, sign in and enter the code. This page finishes by itself.'
          : attempt.state === 'approved' ? 'Codex is connected.'
            : attempt.state === 'expired' ? 'The code expired before it was approved. Start again.' : 'Codex did not complete the login. Start again.',
      }
    return { contract: CONTRACT, account: account(CODEX), login: view }
  }

  function draft(role: Role): WireDraft | null {
    const saved = state.roles[role].draft
    if (!saved) return null
    const entry = catalogModel(saved.choice)
    const expires = saved.testedAt === undefined ? undefined : saved.testedAt + TEST_MINUTES * 60_000
    const stale = saved.state === 'passed' && expires !== undefined && expires <= now()
    return {
      choice: saved.choice, model: entry ? modelRef(entry) : null, state: stale ? 'expired' : saved.state,
      tested_at: saved.testedAt === undefined ? null : iso(saved.testedAt), expires_at: expires === undefined ? null : iso(expires), reason: saved.reason ?? null,
    }
  }

  function roleStatus(role: Role): WireRoleStatus {
    const saved = state.roles[role]
    const entry = catalogModel(saved.applied ?? '')
    const today = state.usage.find(row => row.role === role && row.day === iso().slice(0, 10))
    const reason = !entry ? null
      : !state.accounts[entry.account]?.connected ? `No key is connected for the ${ACCOUNT_TITLES[entry.account]} account.`
        : state.accounts[entry.account].lost ? `${ACCOUNT_TITLES[entry.account]} no longer accepts this sign-in. Sign in again to keep using its models.`
        : !allowed(entry) ? "The model rules do not allow this model's provider."
          : saved.failing ?? null
    // Projects pick an applied choice up over the next reads, as the worker would bring them over.
    if (entry && saved.following < state.projects) saved.following = Math.min(state.projects, saved.following + Math.ceil(state.projects / 2))
    return {
      role, ...ROLE_TITLES[role], revision: saved.revision, model: entry ? modelRef(entry) : null, mixed: false,
      account: entry?.account ?? null, flat_rate: entry?.flat_rate ?? false,
      state: !entry ? 'off' : reason ? 'failing' : 'working', reason,
      last_success: saved.lastSuccess ?? null, calls_today: today?.calls ?? 0, failed_today: today?.failed ?? 0,
      metered_microusd_today: today?.metered_microusd ?? 0, draft: draft(role),
      projects: { total: state.projects, following: entry ? saved.following : state.projects },
    }
  }

  function roleDetail(role: Role): WireRoleDetail {
    const status = roleStatus(role)
    const choices: WireChoice[] = CATALOG.filter(entry => entry.roles.includes(role) && offers(entry)).map(entry => ({
      id: entry.id, provider: entry.provider, model: entry.model, name: entry.name, price: entry.price, account: entry.account,
      account_connected: state.accounts[entry.account].connected, policy_allowed: allowed(entry), policy_reason: allowed(entry) ? null : REFUSED, placement: 'cloud',
      flat_rate: entry.flat_rate, current: status.model?.choice === entry.id,
    }))
    return { contract: CONTRACT, role: status, choices }
  }

  function index(): WireIndex {
    const run = state.index
    if (run.state === 'running' && run.projects.blocked === 0) {
      run.memories.indexed = Math.min(run.memories.total, run.memories.indexed + Math.ceil(run.memories.total / 4))
      run.projects.ready = run.memories.total ? Math.floor((run.memories.indexed / run.memories.total) * run.projects.total) : run.projects.total
      run.projects.indexing = run.projects.total - run.projects.ready
      run.projects.waiting = 0
      if (run.memories.indexed >= run.memories.total) {
        Object.assign(run, { state: 'ready', revision: run.revision + 1, finished_at: iso(), message: 'Every project searches with the new index.' })
        run.projects = { ...run.projects, ready: run.projects.total, indexing: 0 }
      }
    }
    return structuredClone(run)
  }

  function startIndex() {
    const entry = catalogModel(state.roles.search.applied ?? '')
    if (!entry) throw conflict()
    const blocked = state.worker.on < state.projects
    state.index = {
      state: 'running', revision: state.index.revision + 1, model: modelRef(entry), started_at: iso(), finished_at: null,
      projects: { total: state.projects, ready: 0, indexing: 0, waiting: blocked ? 0 : state.projects, blocked: blocked ? state.projects : 0, failed: 0 },
      memories: { total: blocked ? 0 : 5812, indexed: 0 },
      problems: blocked ? [{ project: 'Global memory', state: 'blocked', reason: 'Background model access is off for this project.' }] : [],
      message: "Re-indexing. Search keeps using each project's old index until its new one is complete.",
    }
    record('index', 'search', 'started', { model: entry.model, projects: state.projects })
  }

  const worker = (): WireWorker => {
    const all = state.worker.on === state.projects && state.projects > 0
    const value = all ? 'on' : state.worker.on === 0 ? 'off' : 'mixed'
    return { revision: state.worker.revision, models: value, cloud: value, projects: { total: state.projects, models_on: state.worker.on, cloud_on: state.worker.on } }
  }
  const workerView = (): WireWorkerView => ({
    contract: CONTRACT, worker: worker(),
    message: 'Background jobs call models only where this is on. Turning it off cancels queued model work; new projects copy the global setting.',
  })

  function overview(): WireOverview {
    const roles = ROLES.map(roleStatus)
    const listed = accounts()
    return {
      contract: CONTRACT, roles, accounts: listed, worker: worker(), index: index(),
      setup: {
        account_connected: listed.some(entry => entry.connected),
        models_chosen: roles.some(role => role.state !== 'off'), working: roles.some(role => role.state === 'working'),
      },
    }
  }

  function accountChange(provider: string, changed: boolean, tested: WireAccountChange['tested'], message: string, next: string | null): WireAccountChange {
    return { contract: CONTRACT, changed, tested, message, next_action: next, account: account(provider) }
  }
  const session = (): WireSession => state.signedIn ? { signed_in: true } : { signed_in: false, setup_required: !state.password }
  const inUse = (provider: string) => ROLES.some(role => catalogModel(state.roles[role].applied ?? '')?.account === provider)

  /** EX-39: the guide's own steps, in the service's shape. */
  const firstRun = (): WireFirstRun => {
    const { setup } = state
    const { address, install } = setup
    const total = 61
    const seconds = (time: number) => Math.floor(time / 1000)
    const reported = install?.report
    return {
      finished: setup.finished,
      database: setup.historyHidden ? { state: 'unchecked', applied: null, total: null }
        : { state: setup.pending ? 'needs_update' : 'ready', applied: total - setup.pending, total },
      address: {
        state: !address ? 'todo' : address.problem ? 'failed' : address.mode === 'local' || address.verified ? 'done' : 'waiting',
        mode: address?.mode ?? null, site_origin: address?.site_origin ?? null, agent_origin: address?.agent_origin ?? null,
        site_port: address?.site_port ?? null, agent_port: address?.agent_port ?? null,
        certificate: address?.mode === 'certificate' && address.expires
          ? { expires_at: seconds(address.expires), days_left: Math.floor((address.expires - now()) / 86_400_000), expires_soon: address.expires - now() <= 21 * 86_400_000 }
          : null,
        problem: address?.problem ?? null, here: false, default_site_port: 8443, default_agent_port: 8444,
      },
      agent: {
        state: reported ? (reported.healthy ? 'connected' : 'failed') : install && (install.used || install.expires > now()) ? 'waiting' : 'todo',
        agents: reported?.healthy ? reported.agents : [], failed: reported && !reported.healthy ? reported.failed : [],
        code_expires_at: install && !install.used && !reported && install.expires > now() ? seconds(install.expires) : null,
        remote: !!address?.agent_origin,
      },
    }
  }

  function setupRoute(method: string, part: string | undefined, body: Record<string, unknown>): unknown {
    const { setup } = state
    if (part === 'check' && method === 'GET') {
      return { database: setup.database, account: setup.database === 'ready' && setup.account, guide: !setup.finished } satisfies WireInstallCheck
    }
    if (setup.database !== 'ready') throw new Refusal(503, 'unavailable')
    if (!state.signedIn) throw new Refusal(401, 'sign_in_required')
    if (!part && method === 'GET') return firstRun()
    if (part === 'database' && method === 'POST') {
      if (setup.pending && setup.updateRefused) throw new Refusal(409, 'database_update_refused')
      setup.pending = 0
      return firstRun()
    }
    if (part === 'finish' && method === 'POST') {
      setup.finished = true
      return firstRun()
    }
    if (part === 'address' && method === 'PUT') {
      const secure = (value: unknown) => {
        const text = String(value ?? '').trim().toLowerCase()
        if (!/^https:\/\/[a-z0-9.-]+(:\d+)?\/?$/.test(text)) throw new Refusal(400, 'address_not_https')
        return text.replace(/\/$/, '')
      }
      if (body.mode === 'local') setup.address = { mode: 'local', verified: true }
      else if (body.mode === 'address') {
        const site = secure(body.site_origin)
        setup.address = { mode: 'address', site_origin: site, agent_origin: body.agent_origin ? secure(body.agent_origin) : undefined, verified: setup.address?.site_origin === site && setup.address.verified }
      } else if (body.mode === 'certificate') {
        // The same checks in the same order as the service, on stand-in text: a
        // certificate marked EXPIRED has run out, and the sample pair is for one name.
        const host = String(body.host ?? '').trim().toLowerCase()
        const [sitePort, agentPort] = [Number(body.site_port ?? 8443), Number(body.agent_port ?? 8444)]
        if (!/^[a-z0-9.-]+$/.test(host)) throw new Refusal(400, 'address_not_a_name')
        if (!(sitePort > 0 && agentPort > 0) || sitePort === agentPort) throw new Refusal(400, 'ports_not_usable')
        const certificate = String(body.certificate ?? '')
        if (!certificate.includes('BEGIN CERTIFICATE')) throw new Refusal(400, 'certificate_not_readable')
        if (!String(body.private_key ?? '').includes('PRIVATE KEY')) throw new Refusal(400, 'certificate_key_not_readable')
        if (certificate.includes('EXPIRED')) throw new Refusal(400, 'certificate_expired')
        if (host !== SAMPLE_HOST) throw new Refusal(400, 'certificate_name_mismatch')
        if (setup.busyPorts.includes(sitePort) || setup.busyPorts.includes(agentPort)) throw new Refusal(409, 'port_unavailable')
        const site = `https://${host}${sitePort === 443 ? '' : `:${sitePort}`}`
        setup.address = {
          mode: 'certificate', site_origin: site, agent_origin: `https://${host}:${agentPort}`, site_port: sitePort, agent_port: agentPort,
          verified: setup.address?.site_origin === site && setup.address.verified, expires: now() + (certificate.includes('SOON') ? 10 : 90) * 86_400_000,
        }
      } else throw new Refusal(400, 'invalid_request')
      return firstRun()
    }
    if (part === 'agent' && method === 'POST') {
      const remote = body.remote === true
      if (remote && !setup.address?.agent_origin) throw new Refusal(409, 'no_agent_address')
      const url = remote ? setup.address!.agent_origin! : 'http://127.0.0.1:8190'
      // An earlier report stays what it was only while it was a working one, as in the service.
      setup.install = { expires: now() + 30 * 60_000, used: false, report: setup.install?.report?.healthy ? setup.install.report : undefined }
      const expires = Math.floor(setup.install.expires / 1000)
      return {
        ...firstRun(),
        install: { command: `curl -fsS ${url}/api/memory/v1/host/install.py | python3 - --url ${url} --code ${SAMPLE_INSTALL_CODE}`, expires_at: expires, remote },
      } satisfies WireFirstRun
    }
    throw notFound()
  }

  function route(method: string, path: string, body: Record<string, unknown>, revision: number | undefined): unknown {
    if (state.unreachable) throw new Refusal(503, 'unavailable')
    if (path.split('?')[0].split('/').filter(Boolean)[0] === 'first-run') return setupRoute(method, path.split('?')[0].split('/').filter(Boolean)[1], body)
    if (state.setup.database !== 'ready') throw new Refusal(503, 'unavailable')
    const [resource, ...rest] = path.split('?')[0].split('/').filter(Boolean)
    const query = new URLSearchParams(path.split('?')[1] ?? '')
    const at = (expected: number) => { if (revision !== expected) throw conflict() }

    if (resource === 'session' && method === 'GET' && !rest.length) return session()
    if (resource === 'setup' && method === 'POST') {
      // The service ignores case, spaces and dashes in a code, and refuses every code once a password exists.
      const code = String(body.code ?? '').replace(/[\s-]/g, '').toUpperCase()
      if (state.password || code !== SAMPLE_SETUP_CODE.replace(/-/g, '')) throw new Refusal(403, 'setup_refused')
      if (typeof body.password !== 'string' || body.password.length < 12) throw new Refusal(400, 'password_not_acceptable')
      state.password = body.password
      state.signedIn = true
      return session()
    }
    if (resource === 'sign-in' && method === 'POST') {
      if (state.lockedUntil && state.lockedUntil > now()) throw new Refusal(429, 'too_many_attempts', Math.ceil((state.lockedUntil - now()) / 1000))
      if (!state.password || body.password !== state.password) {
        state.wrongPasswords += 1
        if (state.wrongPasswords >= 5) state.lockedUntil = now() + 15 * 60_000
        throw new Refusal(401, 'invalid_credentials')
      }
      state.wrongPasswords = 0
      state.lockedUntil = undefined
      state.signedIn = true
      return session()
    }
    if (resource === 'sign-out' && method === 'POST') {
      state.signedIn = false
      return undefined
    }

    if (!state.signedIn) throw new Refusal(401, 'sign_in_required')
    // Every change names the revision it was made against and carries a key, as the service requires.
    if (method !== 'GET' && revision === undefined) throw new Refusal(400, 'invalid_request')

    if (resource === 'overview' && method === 'GET') return overview()

    if (resource === 'accounts') {
      if (method === 'GET' && !rest.length) return { contract: CONTRACT, accounts: accounts() }
      const provider = rest[0] ?? ''
      const saved = state.offered.includes(provider) ? state.accounts[provider] : undefined
      if (!saved) throw notFound()
      if (rest[1] === 'login' && provider === CLAUDE && !rest[2]) {
        if (method === 'POST' && state.claudeLogin?.state !== 'pending') {
          state.logins += 1
          state.claudeLogin = { id: `00000000-0000-4000-8000-${String(state.logins).padStart(12, '0')}`, state: 'pending' }
        }
        if (method === 'DELETE') state.claudeLogin = undefined
        if (method === 'PUT') {
          // The pasted code becomes the setup token, connected as a pasted one would be.
          const code = typeof body.code === 'string' ? body.code.trim() : ''
          if (!code || /\s/.test(code)) throw new Refusal(400, 'invalid_request')
          at(saved.revision)
          if (state.claudeLogin?.state !== 'pending') throw conflict()
          if (code.toLowerCase().startsWith('bad')) {
            state.claudeLogin = { ...state.claudeLogin, state: 'failed', reason: 'code_refused' }
            return accountChange(CLAUDE, false, 'failed', 'Claude did not accept that code.', 'Start the sign-in again and paste the newest code.')
          }
          const tested = inUse(CLAUDE)
          state.accounts[CLAUDE] = { connected: true, verified: tested, revision: saved.revision + 1, replacedAt: iso(), verifiedAt: tested ? iso() : undefined }
          state.claudeLogin = { ...state.claudeLogin, state: 'approved' }
          record('account', CLAUDE, saved.connected ? 'replaced' : 'connected', { revision: saved.revision + 1, tested })
          return tested
            ? accountChange(CLAUDE, true, 'passed', 'Connected after a passing live test. Every project uses this sign-in on its next call.', null)
            : accountChange(CLAUDE, true, 'skipped', 'Signed in. No model uses this account yet, so the first model test checks it.', 'Pick a model that uses this account and test it.')
        }
        if (method !== 'GET' && method !== 'POST' && method !== 'DELETE') throw notFound()
        return claudeLogin()
      }
      if (rest[1] === 'cli') {
        if (![CODEX, 'claude-subscription'].includes(provider) || rest[2]) throw notFound()
        const cli = clis.get(provider) ?? {
          managed: true, policy: { mode: 'follow_latest' as const }, revision: 0, in_use: '1.0.0', last_check: iso(), next_check: iso(now() + 3600000), check_outcome: 'completed',
          candidate: '1.1.0', reason: 'The CLI failed Memory’s authenticated structured-output check.', refused: true,
        }
        if (method === 'PUT') {
          if (revision !== cli.revision) throw new Refusal(409, 'revision_conflict')
          if (body.mode !== 'follow_latest' && !(body.mode === 'stay' && typeof body.version === 'string' && /^[0-9][A-Za-z0-9.+-]{0,79}$/.test(body.version))) throw new Refusal(400, 'invalid_request')
          cli.policy = body.mode === 'stay' ? { mode: 'stay', version: body.version as string } : { mode: 'follow_latest' }
          cli.revision += 1
          record('account', provider, 'cli_policy_changed', { policy: cli.policy })
        } else if (method !== 'GET') throw notFound()
        clis.set(provider, cli)
        return cli
      }
      if (rest[1] === 'login') {
        // Only an account connected by a device sign-in has one. Its revision is not compared: nothing stored changes until the approval.
        if (provider !== CODEX || rest[2]) throw notFound()
        if (method === 'POST' && state.login?.state !== 'pending') {
          state.logins += 1
          state.login = { id: `00000000-0000-4000-8000-${String(state.logins).padStart(12, '0')}`, state: 'pending' }
        }
        if (method === 'DELETE') state.login = undefined
        if (method !== 'GET' && method !== 'POST' && method !== 'DELETE') throw notFound()
        return login()
      }
      if (method === 'PUT' && !rest[1]) {
        // A device sign-in is never pasted.
        if (provider === CODEX) throw notFound()
        const key = typeof body.key === 'string' ? body.key : ''
        if (!key || /\s/.test(key)) throw new Refusal(400, 'invalid_request')
        at(saved.revision)
        const refused = key.toLowerCase().startsWith('bad')
        // A vendor checks a new key for free before anything is saved; one it refuses is never stored.
        if (KEY_CHECKED.includes(provider)) {
          const first = !saved.connected
          if (refused) {
            return accountChange(provider, false, 'failed', first ? 'The provider did not accept this key, so it was not saved.' : 'The new key failed its live test. The key in use is unchanged.', 'Check the key and connect again.')
          }
          state.accounts[provider] = { connected: true, verified: true, revision: saved.revision + 1, replacedAt: iso(), verifiedAt: iso() }
          record('account', provider, saved.revision === 0 ? 'connected' : 'replaced', { revision: saved.revision + 1, tested: true })
          return inUse(provider)
            ? accountChange(provider, true, 'passed', 'Connected after a passing live test. Every project uses this key on its next call.', null)
            : accountChange(provider, true, 'passed', 'Connected. The provider accepted this key, and every project uses it on its next call.', first ? 'Pick a model that uses this account and test it.' : null)
        }
        // A key that models already use is tested first; a failed test keeps the old one.
        if (inUse(provider) && refused) {
          return accountChange(provider, false, 'failed', 'The new key failed its live test. The key in use is unchanged.', 'Check the key and connect again.')
        }
        const first = !saved.connected && saved.revision === 0
        const tested = inUse(provider)
        state.accounts[provider] = { connected: true, verified: tested, revision: saved.revision + 1, replacedAt: iso(), verifiedAt: tested ? iso() : undefined, refused }
        record('account', provider, first ? 'connected' : 'replaced', { revision: saved.revision + 1, tested })
        return tested
          ? accountChange(provider, true, 'passed', 'Connected after a passing live test. Every project uses this key on its next call.', null)
          : accountChange(provider, true, 'skipped', 'Saved. No model uses this account yet, so the key is checked by the first model test.', 'Pick a model that uses this account and test it.')
      }
      if (method === 'POST' && rest[1] === 'test') {
        if (!saved.connected) throw notFound()
        at(saved.revision)
        if (!inUse(provider)) throw new Refusal(409, 'credential_untestable')
        saved.verified = !saved.refused && !saved.lost
        saved.verifiedAt = saved.verified ? iso() : undefined
        return saved.verified
          ? accountChange(provider, false, 'passed', 'The stored key works.', null)
          : accountChange(provider, false, 'failed', 'The stored key failed its live test.', 'Replace the key for this account.')
      }
      if (method === 'DELETE' && !rest[1]) {
        if (!saved.connected) throw notFound()
        at(saved.revision)
        // The roles keep their model and say why they fail; nothing falls back to another account.
        state.accounts[provider] = { connected: false, verified: false, revision: saved.revision + 1, replacedAt: saved.replacedAt }
        record('account', provider, 'removed', { revision: saved.revision + 1 })
        return accountChange(provider, true, 'skipped', `Removed. The stored ${provider === CODEX ? 'sign-in' : 'key'} is erased and every project stops using this account at once.`, null)
      }
      throw notFound()
    }

    if (resource === 'roles') {
      const role = rest[0] as Role
      if (!ROLES.includes(role)) throw notFound()
      const saved = state.roles[role]
      if (method === 'GET' && !rest[1]) return roleDetail(role)
      if (rest[1] === 'fallback' && (role === 'writer' || role === 'judge')) {
        const current = fallbacks.get(role) ?? { contract: 'memory.background-fallback.v1', revision: 0, configurations: [], attempts: [] } satisfies BackgroundFallback
        if (method === 'GET') return current
        if (method === 'PUT') {
          if (revision !== current.revision) throw conflict()
          if (body.enabled) {
            const primary = catalogModel(saved.applied ?? '')
            const backup = catalogModel(String(body.choice))
            if (saved.draft?.state !== 'passed' || saved.draft.choice !== body.choice || !primary || !backup) throw new Refusal(409, 'test_required')
            if (primary.account === backup.account) throw new Refusal(400, 'invalid_request')
            const other = state.roles[role === 'writer' ? 'judge' : 'writer']
            if (catalogModel(other.applied ?? '')?.model === backup.model) throw new Refusal(409, 'judge_is_writer')
            current.configurations = [{ surface: role, enabled: true, state: 'primary', primary: { model: primary.model }, backup: { model: backup.model } }]
          } else current.configurations = current.configurations.map(c => ({ ...c, enabled: false, state: 'disabled' }))
          current.revision += 1
          fallbacks.set(role, current)
          return current
        }
      }
      const change = (message: string, started = false): WireRoleChange => ({ contract: CONTRACT, message, role: roleStatus(role), index: started ? index() : null })
      if (method === 'PUT' && rest[1] === 'draft') {
        const choice = String(body.choice ?? '')
        const entry = catalogModel(choice)
        if (choice !== 'off' && !(entry && entry.roles.includes(role) && offers(entry))) throw notFound()
        at(saved.revision)
        saved.draft = { choice, state: 'untested' }
        saved.revision += 1
        return change('Draft saved. Test it before applying; nothing in use changed.')
      }
      if (method === 'POST' && rest[1] === 'test') {
        if (revision !== saved.revision || !saved.draft) throw conflict()
        const entry = catalogModel(saved.draft.choice)
        const key = entry && state.accounts[entry.account]
        const problem = !entry ? undefined
          : !allowed(entry) ? { reason: "The model rules do not allow this model's provider.", message: 'Current memory policy does not allow this operation.' }
            : !key?.connected || key.refused || key.lost ? { reason: 'The account has no working key for this model.', message: 'The model or credential is unavailable in this scope.' }
              : entry.id === FAILING_CHOICE ? { reason: 'The provider was unavailable.', message: 'The provider returned an incompatible response. Review the model revision or adapter.' }
                : undefined
        // A failed test changes nothing that is in use; the draft stays for another try.
        saved.draft = problem ? { choice: saved.draft.choice, state: 'failed', reason: problem.reason } : { choice: saved.draft.choice, state: 'passed', testedAt: now() }
        saved.revision += 1
        if (!problem && key) Object.assign(key, { verified: true, verifiedAt: iso() })
        const reply: WireRoleTest = {
          contract: CONTRACT, verified: !problem,
          message: problem?.message ?? 'The test passed. Apply within fifteen minutes to use it in every project.',
          checks: [{ job: ROLE_TITLES[role].jobs[0], verified: !problem, state: problem ? 'unavailable' : 'ready' }], role: roleStatus(role),
        }
        return reply
      }
      if (method === 'POST' && rest[1] === 'apply') {
        at(saved.revision)
        if (!saved.draft) throw conflict()
        if (draft(role)?.state !== 'passed') throw new Refusal(409, 'test_required')
        const before = saved.applied
        const entry = catalogModel(saved.draft.choice)
        saved.applied = entry?.id
        saved.draft = undefined
        saved.failing = undefined
        saved.lastSuccess = entry ? iso() : saved.lastSuccess
        saved.following = 0
        saved.revision += 1
        record('model', role, 'applied', { model: entry?.model ?? null, previous: before ? [catalogModel(before)!.model] : [], provider: entry?.provider ?? null })
        const started = role === 'search' && before !== saved.applied && !!entry
        if (started) startIndex()
        return change(started ? 'Applied. Every project is re-indexing; search keeps using the old index until the new one is ready.' : 'Applied. Every project follows within a minute.', started)
      }
      throw notFound()
    }

    if (resource === 'index') {
      if (method === 'GET' && !rest.length) return { contract: CONTRACT, index: index() }
      if (method === 'POST' && rest[0] === 'cancel') {
        if (state.index.state !== 'running') throw conflict()
        at(state.index.revision)
        Object.assign(state.index, {
          state: 'cancelled', revision: state.index.revision + 1, finished_at: iso(),
          message: 'Cancelled. Projects that had not switched keep their old index; nothing was removed. Start again to continue.',
        })
        record('index', 'search', 'cancelled', {})
        return { contract: CONTRACT, index: index() }
      }
      if (method === 'POST' && rest[0] === 'start') {
        at(state.index.revision)
        const indexed = state.index.memories.indexed
        startIndex()
        // Starting again continues from what is already indexed.
        state.index.memories.indexed = Math.min(indexed, state.index.memories.total)
        return { contract: CONTRACT, index: index() }
      }
      throw notFound()
    }

    if (resource === 'worker') {
      if (method === 'GET') return workerView()
      if (method === 'PUT') {
        if (typeof body.models !== 'boolean' || typeof body.cloud !== 'boolean' || (body.cloud && !body.models)) throw new Refusal(400, 'invalid_request')
        at(state.worker.revision)
        const on = body.models ? state.projects : 0
        const changed = Math.abs(on - state.worker.on)
        state.worker = { on, revision: state.worker.revision + changed }
        if (on && state.index.state === 'running' && state.index.projects.blocked) {
          Object.assign(state.index, { projects: { ...state.index.projects, blocked: 0, waiting: state.projects }, memories: { total: 5812, indexed: 0 }, problems: [] })
        }
        record('worker', 'all', body.models ? 'opened' : 'closed', { models: body.models, cloud: body.cloud, projects_changed: changed, limited: false })
        return workerView()
      }
    }

    if (resource === 'usage' && method === 'GET') {
      const days = Number(query.get('days') ?? 14)
      if (!Number.isInteger(days) || days < 1 || days > 90) throw new Refusal(400, 'invalid_request')
      const first = iso(now() - (days - 1) * 86_400_000).slice(0, 10)
      const reply: WireUsage = { contract: CONTRACT, days, time_zone: 'UTC', rows: state.usage.filter(row => row.day >= first) }
      return reply
    }

    if (resource === 'history' && method === 'GET') {
      const after = query.get('after')
      const rows = state.history.filter(entry => after === null || entry.id < Number(after))
      const items = rows.slice(0, pageSize)
      const partial = rows.length > pageSize
      const reply: WireHistory = { contract: CONTRACT, items, partial, limit: pageSize, next_cursor: partial ? items[items.length - 1].id : null }
      return reply
    }

    throw notFound()
  }

  const transport: Transport = async (input, init) => {
    const method = (init?.method ?? 'GET').toUpperCase()
    const path = input.startsWith(API_BASE) ? input.slice(API_BASE.length) : input
    let body: Record<string, unknown> = {}
    if (typeof init?.body === 'string' && init.body) body = JSON.parse(init.body) as Record<string, unknown>
    const sent = new Headers(init?.headers)
    const match = sent.get('if-match')
    const key = sent.get('idempotency-key')
    // Secrets are checked and dropped; the log keeps only that one was sent.
    requests.push({
      method, path, revision: match ?? undefined,
      body: init?.body === undefined ? undefined : 'key' in body || 'password' in body || 'private_key' in body ? '(secret)' : body,
    })
    const headers: Record<string, string> = { 'content-type': 'application/json', 'cache-control': 'no-store' }
    try {
      // The same key again gets the first answer and changes nothing twice.
      const repeat = key !== null && answered.has(key)
      const reply = repeat ? answered.get(key!) : route(method, path, body, match !== null && key ? Number(match) : undefined)
      if (key !== null && !repeat) answered.set(key, reply)
      return reply === undefined ? new Response(null, { status: 204, headers }) : new Response(JSON.stringify(reply), { status: 200, headers })
    } catch (error) {
      if (!(error instanceof Refusal)) throw error
      if (error.retryAfterSeconds !== undefined) headers['retry-after'] = String(error.retryAfterSeconds)
      const refusal = { code: error.code, message: 'Memory request could not be completed', request_id: '1df9abb5-9c6e-4d84-aa5b-771080ab9cc9' }
      return new Response(JSON.stringify(refusal), { status: error.status, headers })
    }
  }

  return { transport, state, requests }
}

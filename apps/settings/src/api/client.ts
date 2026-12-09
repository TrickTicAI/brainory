import {
  ROLES, type BackgroundFallback, type CliPolicy, type CliStatus, type Account, type AccountChoices, type AccountResult, type AddressChange, type DeviceLogin, type FirstRun, type HistoryPage, type InstallCheck,
  type ModelRef, type Overview, type Reindex, type Role, type RoleConfig, type RoleResult, type RoleStatus, type Session, type UsageReport, type Worker,
} from './types'
import type {
  WireAccount, WireAccountChange, WireAccountLogin, WireAccounts, WireChoice, WireFirstRun, WireHistory, WireIndex, WireIndexView, WireInstallCheck,
  WireModelRef, WireOverview,
  WireRefusal, WireRoleChange, WireRoleDetail, WireRoleStatus, WireRoleTest, WireSession, WireUsage, WireWorker, WireWorkerView,
} from './wire'

export const API_BASE = 'api/settings/v1'

export type Transport = (input: string, init?: RequestInit) => Promise<Response>

/** A refusal from the service, or `network` when it could not be reached at all. */
export class ApiError extends Error {
  constructor(readonly code: string, readonly status: number, readonly retryAfterSeconds?: number) {
    super(code)
    this.name = 'ApiError'
  }
}

/** Each change is sent once: the service answers a repeat of the same key with the first answer. */
function requestKey(): string {
  return globalThis.crypto?.randomUUID?.() ?? `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}-${Math.random().toString(36).slice(2)}`
}

const dollars = (microusd: number) => microusd / 1_000_000
const modelRef = (model: WireModelRef): ModelRef => ({ choice: model.choice, name: model.name ?? model.model })

function reindexView(index: WireIndex): Reindex {
  return {
    state: index.state, model: index.model ? modelRef(index.model) : undefined, projects: index.projects, memories: index.memories,
    problems: index.problems.map(problem => ({ project: problem.project, state: problem.state, reason: problem.reason ?? undefined })),
  }
}

const stamp = (seconds: number | null | undefined) => seconds == null ? undefined : new Date(seconds * 1000).toISOString()

/** The guide's state as the pages use it: no nulls, times as text. */
function firstRunView(reply: WireFirstRun): FirstRun {
  const { address, agent, install } = reply
  return {
    finished: reply.finished,
    database: { state: reply.database.state, applied: reply.database.applied ?? undefined, total: reply.database.total ?? undefined },
    address: {
      state: address.state, mode: address.mode ?? undefined, site_origin: address.site_origin ?? undefined, agent_origin: address.agent_origin ?? undefined,
      site_port: address.site_port ?? undefined, agent_port: address.agent_port ?? undefined, problem: address.problem ?? undefined, here: address.here,
      certificate: address.certificate
        ? { expires_at: stamp(address.certificate.expires_at), days_left: address.certificate.days_left ?? undefined, expires_soon: address.certificate.expires_soon }
        : undefined,
      defaults: { site_port: address.default_site_port, agent_port: address.default_agent_port },
    },
    agent: { state: agent.state, agents: agent.agents, failed: agent.failed, code_expires_at: stamp(agent.code_expires_at), remote: agent.remote },
    install: install ? { command: install.command, expires_at: stamp(install.expires_at)!, remote: install.remote } : undefined,
  }
}

const workerView = (worker: WireWorker): Worker => ({ models: worker.models, projects: { total: worker.projects.total, on: worker.projects.models_on } })

export function createClient(transport: Transport) {
  // What the service last said about each thing, so a change can name the
  // revision it was made against. A stale one is refused, never applied.
  const accounts = new Map<string, WireAccount>()
  const roles = new Map<Role, WireRoleStatus>()
  const choices = new Map<Role, WireChoice[]>()
  let indexRevision: number | undefined
  let workerRevision: number | undefined
  // A page asks again on a timer while projects follow a change. An answer
  // that was asked for before a draft, test or apply and arrives after it
  // must not undo it on the page: `asked` orders requests, and `settled` is
  // when each role's last change was answered.
  let asked = 0
  const settled = new Map<Role, number>()
  /** The role as last changed here, when `status` was asked for before that change was answered. */
  const freshest = (status: WireRoleStatus, at: number): WireRoleStatus => {
    const known = roles.get(status.role)
    return known && (settled.get(status.role) ?? 0) > at ? known : status
  }

  async function call<T>(method: string, path: string, options: { body?: unknown; revision?: number } = {}): Promise<T> {
    const headers: Record<string, string> = { accept: 'application/json' }
    if (options.body !== undefined) headers['content-type'] = 'application/json'
    if (options.revision !== undefined) {
      headers['if-match'] = String(options.revision)
      headers['idempotency-key'] = requestKey()
    }
    let response: Response
    try {
      response = await transport(`${API_BASE}${path}`, {
        method, headers, credentials: 'same-origin', body: options.body === undefined ? undefined : JSON.stringify(options.body),
      })
    } catch {
      throw new ApiError('network', 0)
    }
    if (response.status === 204) return undefined as T
    let parsed: unknown
    try { parsed = await response.json() } catch { parsed = undefined }
    if (!response.ok) {
      const wait = Number(response.headers.get('retry-after'))
      throw new ApiError((parsed as WireRefusal | undefined)?.code ?? 'unexpected', response.status, Number.isFinite(wait) && wait > 0 ? wait : undefined)
    }
    return parsed as T
  }

  /** A change against the revision last read. When the service says that is stale, the next try reads again. */
  async function change<T>(forget: () => void, send: () => Promise<T>): Promise<T> {
    try { return await send() } catch (error) {
      if (error instanceof ApiError && (error.code === 'revision_conflict' || error.code === 'not_found')) forget()
      throw error
    }
  }

  const sessionView = (session: WireSession): Session => ({
    state: session.signed_in ? 'signed_in' : session.setup_required ? 'setup_required' : 'signed_out',
    ...(session.embedded ? { embedded: true, manageModels: session.manage_models === true } : {}),
  })

  function keepAccounts(list: WireAccount[]) {
    accounts.clear()
    for (const account of list) accounts.set(account.provider, account)
  }
  const accountName = (provider: string) => accounts.get(provider)?.title ?? provider

  function accountView(account: WireAccount): Account {
    accounts.set(account.provider, account)
    return {
      provider: account.provider, name: account.title, kind: account.connection,
      background_pause: account.background_pause ?? undefined,
      state: !account.connected ? 'not_connected' : account.sign_in_again ? 'sign_in_again' : account.verified ? 'connected' : 'unchecked',
      saved_at: account.connected ? account.replaced_at ?? undefined : undefined,
      checked_at: account.verified_at ?? undefined, used_by: account.used_by,
    }
  }

  const loginView = (reply: WireAccountLogin): DeviceLogin => ({
    state: reply.login.state, verification_url: reply.login.verification_url ?? undefined, user_code: reply.login.user_code ?? undefined,
    expires_at: reply.login.expires_at ?? undefined, needs_code: reply.login.needs_code === true, account: accountView(reply.account),
  })

  const accountResult = (reply: WireAccountChange): AccountResult => ({
    changed: reply.changed, tested: reply.tested, message: reply.message, next: reply.next_action ?? undefined, account: accountView(reply.account),
  })

  function statusView(status: WireRoleStatus): RoleStatus {
    roles.set(status.role, status)
    const known = status.account ? accounts.get(status.account) : undefined
    return {
      role: status.role, state: status.state, mixed: status.mixed,
      model: status.model ? modelRef(status.model) : undefined,
      account: status.account ? { provider: status.account, name: accountName(status.account) } : undefined,
      reason: status.reason ?? undefined,
      fix: status.state !== 'failing' ? undefined : known && (!known.connected || known.sign_in_again) ? 'account' : 'model',
      last_success_at: status.last_success ?? undefined,
      today: { calls: status.calls_today, failures: status.failed_today, cost_usd: status.flat_rate ? null : dollars(status.metered_microusd_today) },
      projects: status.projects,
    }
  }

  function configView(status: WireRoleStatus, offered: WireChoice[]): RoleConfig {
    choices.set(status.role, offered)
    const groups = new Map<string, AccountChoices>()
    for (const choice of offered) {
      const key = choice.account ?? ''
      const group = groups.get(key) ?? {
        provider: choice.account ?? undefined, name: choice.account ? accountName(choice.account) : 'Built in',
        connected: choice.account_connected, flat_rate: choice.flat_rate, models: [],
      }
      group.models.push({
        choice: choice.id, name: choice.name ?? choice.model, allowed: choice.policy_allowed, refused: choice.policy_reason ?? undefined,
        price: choice.price ? { input_usd: dollars(choice.price.input_microusd_per_million_tokens), output_usd: dollars(choice.price.output_microusd_per_million_tokens) } : undefined,
      })
      groups.set(key, group)
    }
    const draft = status.draft
    return {
      role: status.role, status: statusView(status),
      applied: status.model ? { ...modelRef(status.model), provider: status.account ?? undefined } : undefined,
      draft: draft ? {
        choice: draft.choice, model: draft.model ? modelRef(draft.model) : undefined, state: draft.state,
        tested_at: draft.tested_at ?? undefined, reason: draft.reason ?? undefined,
      } : undefined,
      choices: [...groups.values()].map(group => ({ ...group, models: group.models.sort((left, right) => left.name.localeCompare(right.name)) }))
        .sort((left, right) => left.name.localeCompare(right.name)),
    }
  }

  async function roleDetail(role: Role): Promise<RoleConfig> {
    const at = ++asked
    const detail = await call<WireRoleDetail>('GET', `/roles/${role}`)
    return configView(freshest(detail.role, at), detail.choices)
  }

  /** The role as it is after a change. The choices on offer do not change with a draft, a test or an apply. */
  async function afterChange(status: WireRoleStatus): Promise<RoleConfig> {
    settled.set(status.role, ++asked)
    const offered = choices.get(status.role)
    return offered ? configView(status, offered) : roleDetail(status.role)
  }

  async function roleRevision(role: Role): Promise<number> {
    return (roles.get(role) ?? (await call<WireRoleDetail>('GET', `/roles/${role}`)).role).revision
  }

  async function accountRevision(provider: string): Promise<number> {
    if (!accounts.has(provider)) keepAccounts((await call<WireAccounts>('GET', '/accounts')).accounts)
    return accounts.get(provider)?.revision ?? 0
  }

  const forgetRole = (role: Role) => () => { roles.delete(role) }
  const forgetAccount = (provider: string) => () => { accounts.delete(provider) }

  async function draft(role: Role, choice: string): Promise<WireRoleChange> {
    const revision = await roleRevision(role)
    return change(forgetRole(role), () => call<WireRoleChange>('PUT', `/roles/${role}/draft`, { body: { choice }, revision }))
  }

  return {
    session: () => call<WireSession>('GET', '/session').then(sessionView),
    setUp: (code: string, password: string) => call<WireSession>('POST', '/setup', { body: { code, password } }).then(sessionView),
    signIn: (password: string) => call<WireSession>('POST', '/sign-in', { body: { password } }).then(sessionView),
    signOut: () => call<void>('POST', '/sign-out').then((): Session => ({ state: 'signed_out' })),
    /** Before sign-in: is this install ready for its first password. */
    installCheck: () => call<WireInstallCheck>('GET', '/first-run/check') as Promise<InstallCheck>,
    /** The first-run guide's own steps: database, address and the first coding agent. */
    firstRun: () => call<WireFirstRun>('GET', '/first-run').then(firstRunView),
    updateDatabase: () => call<WireFirstRun>('POST', '/first-run/database').then(firstRunView),
    /** Checked, applied at once and saved. A certificate and its key are sent once and never read back. */
    setAddress: (change: AddressChange) => call<WireFirstRun>('PUT', '/first-run/address', { body: change }).then(firstRunView),
    /** A new copyable install step; an earlier unused one stops working. */
    newInstallStep: (remote: boolean) => call<WireFirstRun>('POST', '/first-run/agent', { body: { remote } }).then(firstRunView),
    finishFirstRun: () => call<WireFirstRun>('POST', '/first-run/finish').then(firstRunView),

    /** Embedded only: spends the ADE's one-time ticket for a session (docs/specs/memory-embed.md). Resolves with when it ends. */
    embedSignIn: (ticket: string, parentOrigin: string) =>
      call<WireSession>('POST', '/embed/session', { body: { ticket, parent_origin: parentOrigin } })
        .then(session => ({ expiresAt: session.expires_at ?? 0, manageModels: session.manage_models === true })),

    async overview(): Promise<Overview> {
      const at = ++asked
      const reply = await call<WireOverview>('GET', '/overview')
      keepAccounts(reply.accounts)
      indexRevision = reply.index.revision
      workerRevision = reply.worker.revision
      return {
        roles: reply.roles.map(role => statusView(freshest(role, at))), setup: reply.setup, reindex: reindexView(reply.index), worker: workerView(reply.worker),
        accounts: reply.accounts.map(accountView),
      }
    },

    async accounts(): Promise<Account[]> {
      const reply = await call<WireAccounts>('GET', '/accounts')
      keepAccounts(reply.accounts)
      return reply.accounts.map(accountView)
    },
    async cliStatus(provider: string): Promise<CliStatus | null> {
      try { return await call<CliStatus>('GET', `/accounts/${provider}/cli`) }
      catch (error) { if (error instanceof ApiError && error.status === 404) return null; throw error }
    },
    setCliPolicy: (provider: string, policy: CliPolicy, revision: number) =>
      call<CliStatus>('PUT', `/accounts/${provider}/cli`, { body: policy, revision }),
    /** Connect or replace. A key that models already use is tested first; a failed test keeps the old key (`changed: false`). */
    async saveKey(provider: string, key: string): Promise<AccountResult> {
      const revision = await accountRevision(provider)
      return accountResult(await change(forgetAccount(provider), () => call<WireAccountChange>('PUT', `/accounts/${provider}`, { body: { key }, revision })))
    },
    async testAccount(provider: string): Promise<AccountResult> {
      const revision = await accountRevision(provider)
      return accountResult(await change(forgetAccount(provider), () => call<WireAccountChange>('POST', `/accounts/${provider}/test`, { revision })))
    },
    async removeAccount(provider: string): Promise<AccountResult> {
      const revision = await accountRevision(provider)
      return accountResult(await change(forgetAccount(provider), () => call<WireAccountChange>('DELETE', `/accounts/${provider}`, { revision })))
    },

    /** The sign-in that is waiting, if any. */
    deviceLogin: (provider: string) => call<WireAccountLogin>('GET', `/accounts/${provider}/login`).then(loginView),
    /** Asks for a link and a code, or returns the ones already waiting. Nothing is connected until the owner approves. */
    async startDeviceLogin(provider: string): Promise<DeviceLogin> {
      const revision = await accountRevision(provider)
      return loginView(await call<WireAccountLogin>('POST', `/accounts/${provider}/login`, { revision }))
    },
    /** The code the provider showed the owner. The service turns it into the account's sign-in and tests it, as a pasted key. */
    async sendLoginCode(provider: string, code: string): Promise<AccountResult> {
      const revision = await accountRevision(provider)
      return accountResult(await change(forgetAccount(provider), () => call<WireAccountChange>('PUT', `/accounts/${provider}/login`, { body: { code }, revision })))
    },
    async cancelDeviceLogin(provider: string): Promise<DeviceLogin> {
      const revision = await accountRevision(provider)
      return loginView(await call<WireAccountLogin>('DELETE', `/accounts/${provider}/login`, { revision }))
    },

    /** Every role with what it uses, what is being tried and what each account offers for it. */
    async roles(): Promise<RoleConfig[]> {
      keepAccounts((await call<WireAccounts>('GET', '/accounts')).accounts)
      return Promise.all(ROLES.map(roleDetail))
    },
    async draftRole(role: Role, choice: string): Promise<RoleResult> {
      const reply = await draft(role, choice)
      return { config: await afterChange(reply.role), message: reply.message }
    },
    /** Tests the choice being tried. With none, the model in use becomes the choice being tried, so Test checks it still answers. */
    async testRole(role: Role): Promise<RoleResult> {
      const known = roles.get(role) ?? (await call<WireRoleDetail>('GET', `/roles/${role}`)).role
      let revision = known.revision
      if (!known.draft) {
        if (!known.model) throw new ApiError('no_selection', 409)
        revision = (await draft(role, known.model.choice)).role.revision
      }
      const reply = await change(forgetRole(role), () => call<WireRoleTest>('POST', `/roles/${role}/test`, { revision }))
      return { config: await afterChange(reply.role), message: reply.message }
    },
    fallback: (role: Role) => call<BackgroundFallback>('GET', `/roles/${role}/fallback`),
    setFallback: (role: Role, revision: number, enabled: boolean, choice?: string) =>
      call<BackgroundFallback>('PUT', `/roles/${role}/fallback`, { revision, body: { enabled, choice: choice ?? null } }),
    async applyRole(role: Role): Promise<RoleResult> {
      const revision = await roleRevision(role)
      const reply = await change(forgetRole(role), () => call<WireRoleChange>('POST', `/roles/${role}/apply`, { revision }))
      if (reply.index) indexRevision = reply.index.revision
      return { config: await afterChange(reply.role), message: reply.message, reindex: reply.index ? reindexView(reply.index) : undefined }
    },

    async reindex(): Promise<Reindex> {
      const reply = await call<WireIndexView>('GET', '/index')
      indexRevision = reply.index.revision
      return reindexView(reply.index)
    },
    /** `cancel` stops the backfills; `start` continues from what is already indexed. Nothing is removed either way. */
    async changeReindex(action: 'cancel' | 'start'): Promise<Reindex> {
      const revision = indexRevision ?? (await call<WireIndexView>('GET', '/index')).index.revision
      const reply = await change(() => { indexRevision = undefined }, () => call<WireIndexView>('POST', `/index/${action}`, { revision }))
      indexRevision = reply.index.revision
      return reindexView(reply.index)
    },

    /** Lets background jobs call models in every project, or stops them. */
    async setWorker(on: boolean): Promise<Worker> {
      const revision = workerRevision ?? (await call<WireWorkerView>('GET', '/worker')).worker.revision
      const reply = await change(() => { workerRevision = undefined }, () => call<WireWorkerView>('PUT', '/worker', { body: { models: on, cloud: on }, revision }))
      workerRevision = reply.worker.revision
      return workerView(reply.worker)
    },

    async usage(days: number): Promise<UsageReport> {
      const reply = await call<WireUsage>('GET', `/usage?days=${days}`)
      return {
        days: reply.days,
        rows: reply.rows.map(row => ({
          limit_refusals: (row.concurrency_refusals ?? 0) + (row.hourly_refusals ?? 0) + (row.spend_refusals ?? 0),
          date: row.day, role: row.role, calls: row.calls, failures: row.failed, unknown_cost_calls: row.unknown_cost_calls,
          // Calls on a flat subscription are counted, never priced.
          cost_usd: row.calls > 0 && row.flat_rate_calls >= row.calls ? null : dollars(row.metered_microusd),
        })),
      }
    },
    /** Newest first, a hundred at a time; `older` asks for the next hundred. */
    async history(older?: number): Promise<HistoryPage> {
      // A history line names an account by its ID; the account list has its name.
      if (!accounts.size) keepAccounts((await call<WireAccounts>('GET', '/accounts')).accounts)
      const reply = await call<WireHistory>('GET', older === undefined ? '/history' : `/history?after=${older}`)
      return {
        older: reply.next_cursor ?? undefined,
        entries: reply.items.map(item => ({
          id: item.id, at: item.changed_at, actor: item.actor.kind, kind: item.kind, subject: item.subject, action: item.action,
          account: item.kind === 'account' ? accountName(item.subject) : typeof item.detail.account === 'string' ? accountName(item.detail.account) : undefined,
          model: typeof item.detail.model === 'string' ? item.detail.model : undefined,
          cliVersion: item.action === 'cli_version_qualified' && typeof item.detail.version === 'string' ? item.detail.version : undefined,
          cliPolicy: item.action === 'cli_policy_changed' ? item.detail.policy as CliPolicy : undefined,
          rateLimitedUntil: item.action === 'cli_check_rate_limited' ? typeof item.detail.until === 'string' ? item.detail.until : null : undefined,
        })),
      }
    },
  }
}

export type SettingsApi = ReturnType<typeof createClient>

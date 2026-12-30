import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it, vi } from 'vitest'
import { ApiError, createClient } from '../api/client'
import { ROLES } from '../api/types'
import { createFakeBackend, type FakeOptions } from './backend'
import { choiceOf } from './catalog'
import {
  SAMPLE_CERTIFICATE, SAMPLE_CERTIFICATE_KEY, SAMPLE_HOST, SAMPLE_PASSWORD, SAMPLE_SETUP_CODE, SCENARIOS, type ScenarioName,
} from './scenarios'

const NOW = Date.UTC(2026, 9, 11, 12)
const open = (scenario: ScenarioName, options: FakeOptions = {}) => {
  const backend = createFakeBackend({ scenario, now: () => NOW, ...options })
  return { backend, api: createClient(backend.transport) }
}
const refused = async (work: Promise<unknown>) => {
  try { await work } catch (error) { return error instanceof ApiError ? error.code : String(error) }
  return 'accepted'
}

/** The service's published examples of its own replies (docs/specs/memory-settings-api.md). */
const published = (name: string) => JSON.parse(readFileSync(join(process.cwd(), '../../docs/specs/fixtures/memory-settings', name), 'utf8')) as unknown

/** Where two JSON values differ in shape: a missing or extra field, or a different kind of value. Null matches anything. */
function shapeDifferences(real: unknown, fake: unknown, path = '$'): string[] {
  if (real === null || fake === null) return []
  if (Array.isArray(real) || Array.isArray(fake)) {
    if (!Array.isArray(real) || !Array.isArray(fake)) return [`${path}: one is a list`]
    return real.length && fake.length ? shapeDifferences(real[0], fake[0], `${path}[]`) : []
  }
  if (typeof real !== typeof fake) return [`${path}: ${typeof real} here, ${typeof fake} in the test backend`]
  if (typeof real !== 'object') return []
  const [left, right] = [real as Record<string, unknown>, fake as Record<string, unknown>]
  // `detail` holds whatever the change was; its fields differ by kind of change.
  if (path.endsWith('.detail')) return []
  return [
    ...Object.keys(left).filter(key => !(key in right)).map(key => `${path}.${key}: missing from the test backend`),
    ...Object.keys(right).filter(key => !(key in left)).map(key => `${path}.${key}: not in the service's reply`),
    ...Object.keys(left).filter(key => key in right).flatMap(key => shapeDifferences(left[key], right[key], `${path}.${key}`)),
  ]
}

describe('the contract', () => {
  it('answers in exactly the shapes the service publishes', async () => {
    const backend = createFakeBackend({ scenario: 'working', now: () => NOW })
    let key = 0
    const ask = async (method: string, path: string, body?: unknown, revision?: number) => {
      const headers: Record<string, string> = revision === undefined ? {} : { 'if-match': String(revision), 'idempotency-key': `contract-${key++}` }
      const response = await backend.transport(`api/settings/v1${path}`, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) })
      return await response.json() as Record<string, any>
    }
    const same = (name: string, reply: unknown) => expect(shapeDifferences(published(name), reply), name).toEqual([])

    // EX-39: the first-run guide's replies, with a certificate installed so every field has a value.
    same('first-run-check.json', await ask('GET', '/first-run/check'))
    same('first-run.json', await ask('PUT', '/first-run/address', { mode: 'certificate', host: SAMPLE_HOST, certificate: SAMPLE_CERTIFICATE, private_key: SAMPLE_CERTIFICATE_KEY }))
    same('first-run-install.json', await ask('POST', '/first-run/agent', { remote: false }))
    same('first-run.json', await ask('GET', '/first-run'))

    same('overview.json', await ask('GET', '/overview'))
    same('accounts.json', await ask('GET', '/accounts'))
    same('account-connected.json', await ask('PUT', '/accounts/openrouter', { key: 'example-key' }, 1))
    same('account-test-failed.json', await ask('POST', '/accounts/openrouter/test', undefined, 2))
    const writer = await ask('GET', '/roles/writer')
    same('role-writer.json', writer)
    same('role-search.json', await ask('GET', '/roles/search'))
    const drafted = await ask('PUT', '/roles/writer/draft', { choice: choiceOf('google/gemini-2.5-flash') }, writer.role.revision)
    same('role-applied.json', drafted)
    const tested = await ask('POST', '/roles/writer/test', undefined, drafted.role.revision)
    same('role-test-passed.json', tested)
    same('role-applied.json', await ask('POST', '/roles/writer/apply', undefined, tested.role.revision))
    const search = await ask('PUT', '/roles/search/draft', { choice: choiceOf('voyageai/voyage-4') }, 3)
    const searchTest = await ask('POST', '/roles/search/test', undefined, search.role.revision)
    same('role-search-applied.json', await ask('POST', '/roles/search/apply', undefined, searchTest.role.revision))
    same('index-running.json', await ask('GET', '/index'))
    same('worker.json', await ask('GET', '/worker'))
    same('usage.json', await ask('GET', '/usage?days=7'))
    same('history.json', await ask('GET', '/history'))
    same('error-revision-conflict.json', await ask('POST', '/roles/judge/apply', undefined, 999))
  })

  it('answers a device sign-in in the shapes the service publishes', async () => {
    const backend = createFakeBackend({ scenario: 'every-account', now: () => NOW })
    const ask = async (method: string) => {
      const headers: Record<string, string> = method === 'GET' ? {} : { 'if-match': '0', 'idempotency-key': `login-${method}` }
      return await (await backend.transport('api/settings/v1/accounts/codex-subscription/login', { method, headers })).json() as unknown
    }
    expect(shapeDifferences(published('account-login-pending.json'), await ask('POST'))).toEqual([])
    backend.state.login!.outcome = 'approved'
    expect(shapeDifferences(published('account-login-approved.json'), await ask('GET'))).toEqual([])
  })

  it('has a starting state for every scenario, and every page can load from it', async () => {
    for (const scenario of Object.keys(SCENARIOS) as ScenarioName[]) {
      const { api } = open(scenario)
      if (scenario === 'unreachable') {
        expect(await refused(api.session())).toBe('unavailable')
        continue
      }
      const session = await api.session()
      if (session.state !== 'signed_in') continue
      const overview = await api.overview()
      expect(overview.roles.map(role => role.role), scenario).toEqual([...ROLES])
      expect((await api.accounts()).length, scenario).toBeGreaterThan(0)
      expect(await api.roles(), scenario).toHaveLength(4)
      expect((await api.usage(30)).days, scenario).toBe(30)
      await api.history()
      await api.reindex()
    }
  })
})

describe('sign-in', () => {
  it('sets the first password once, with a valid code and twelve characters', async () => {
    const { api } = open('first-run')
    expect((await api.session()).state).toBe('setup_required')
    expect(await refused(api.setUp('WRONG-CODE', 'a long enough password'))).toBe('setup_refused')
    expect(await refused(api.setUp(SAMPLE_SETUP_CODE, 'too short'))).toBe('password_not_acceptable')
    // Typed by hand: case, spaces and dashes do not matter.
    expect((await api.setUp(SAMPLE_SETUP_CODE.toLowerCase().replace(/-/g, ' '), 'a long enough password')).state).toBe('signed_in')
    expect(await refused(api.setUp(SAMPLE_SETUP_CODE, 'another long password'))).toBe('setup_refused')
  })

  it('locks after five wrong passwords and refuses everything while signed out', async () => {
    const { api } = open('signed-out')
    expect(await refused(api.overview())).toBe('sign_in_required')
    for (let attempt = 0; attempt < 5; attempt += 1) expect(await refused(api.signIn('wrong'))).toBe('invalid_credentials')
    const locked = await api.signIn(SAMPLE_PASSWORD).catch(error => error as ApiError)
    expect(locked).toMatchObject({ code: 'too_many_attempts', status: 429, retryAfterSeconds: 900 })
  })

  it('signs out with an empty answer', async () => {
    const { api } = open('working')
    expect((await api.signOut()).state).toBe('signed_out')
    expect(await refused(api.accounts())).toBe('sign_in_required')
  })
})

describe('changes', () => {
  it('name the revision they were made against, carry a key once, and never repeat', async () => {
    const { backend, api } = open('connected')
    await api.roles()
    await api.draftRole('writer', choiceOf('anthropic/claude-haiku-4.5'))
    const sent = backend.requests.filter(request => request.method !== 'GET')
    expect(sent).toHaveLength(1)
    expect(sent[0]).toMatchObject({ method: 'PUT', path: '/roles/writer/draft', revision: '1' })

    const headers = { 'if-match': '2', 'idempotency-key': 'same-key' }
    const first = await (await backend.transport('api/settings/v1/roles/writer/test', { method: 'POST', headers })).json()
    const again = await (await backend.transport('api/settings/v1/roles/writer/test', { method: 'POST', headers })).json()
    expect(again).toEqual(first)
    expect(backend.state.roles.writer.revision).toBe(3)
    const bare = await backend.transport('api/settings/v1/roles/writer/apply', { method: 'POST' })
    expect([bare.status, (await bare.json()).code]).toEqual([400, 'invalid_request'])
  })

  it('refuse a stale revision, and the next try reads again', async () => {
    const { backend, api } = open('connected')
    await api.roles()
    backend.state.roles.judge.revision = 9
    expect(await refused(api.draftRole('judge', choiceOf('google/gemini-2.5-flash')))).toBe('revision_conflict')
    expect(backend.state.roles.judge.draft).toBeUndefined()
    await api.draftRole('judge', choiceOf('google/gemini-2.5-flash'))
    expect(backend.state.roles.judge.draft?.choice).toBe(choiceOf('google/gemini-2.5-flash'))
  })
})

describe('accounts', () => {
  it('keeps the saved key when a replacement is refused, and never logs or returns a secret', async () => {
    const { backend, api } = open('working')
    const before = backend.state.accounts.openrouter.replacedAt
    const result = await api.saveKey('openrouter', 'bad-key-from-the-wrong-account')
    expect(result).toMatchObject({ changed: false, tested: 'failed', message: 'The new key failed its live test. The key in use is unchanged.' })
    expect(backend.state.accounts.openrouter.replacedAt).toBe(before)
    expect((await api.saveKey('openrouter', 'sk-or-good-0123456789')).tested).toBe('passed')
    expect(JSON.stringify([backend.requests, await api.accounts(), await api.history()])).not.toMatch(/sk-or-good|bad-key/)
    expect(backend.requests.filter(request => request.path === '/accounts/openrouter').map(request => request.body)).toEqual(['(secret)', '(secret)'])
  })

  it('saves a first key unchecked, and the first model test checks it', async () => {
    const { api } = open('empty')
    const result = await api.saveKey('openrouter', 'sk-or-new-0123456789')
    expect(result).toMatchObject({ changed: true, tested: 'skipped', account: { state: 'unchecked' } })
    expect(await refused(api.testAccount('openrouter'))).toBe('credential_untestable')
    await api.roles()
    await api.draftRole('ranking', choiceOf('voyageai/rerank-3'))
    expect((await api.testRole('ranking')).config.draft?.state).toBe('passed')
    expect((await api.accounts()).find(account => account.provider === 'openrouter')?.state).toBe('connected')
  })

  it('offers the cheaper Ranking model beside the one in use and switches only when it is applied', async () => {
    const { api } = open('working')
    const [full, lite] = ['voyageai/rerank-3', 'voyageai/rerank-3-lite']
    const ranking = async () => (await api.roles()).find(role => role.role === 'ranking')!
    const before = await ranking()
    expect(before.choices.flatMap(group => group.models.map(model => model.name))).toEqual([full, lite])
    expect(before.applied?.choice).toBe(choiceOf(full))
    await api.draftRole('ranking', choiceOf(lite))
    await api.testRole('ranking')
    expect((await ranking()).applied?.choice).toBe(choiceOf(full))
    expect((await api.applyRole('ranking')).config.applied?.choice).toBe(choiceOf(lite))
  })

  it('leaves the roles of a removed account on their model, failing with the reason', async () => {
    const { api } = open('working')
    expect((await api.removeAccount('claude-subscription')).account.state).toBe('not_connected')
    const judge = (await api.overview()).roles.find(role => role.role === 'judge')
    expect(judge).toMatchObject({ state: 'failing', fix: 'account', reason: 'No key is connected for the Claude subscription account.', model: { name: 'claude-sonnet-5-5' } })
    expect((await api.history()).entries[0]).toMatchObject({ kind: 'account', action: 'removed', account: 'Claude subscription' })
  })

  it('connects Codex by a sign-in the owner approves elsewhere, never by a pasted key', async () => {
    const { backend, api } = open('every-account')
    expect(await refused(api.saveKey('codex-subscription', 'sk-pasted-0123456789'))).toBe('not_found')
    const started = await api.startDeviceLogin('codex-subscription')
    expect(started).toMatchObject({ state: 'pending', verification_url: 'https://auth.openai.com/codex/device', user_code: 'ABCD-12345', account: { state: 'not_connected', kind: 'device_login' } })
    // Asking again while one waits returns the same code.
    expect((await api.startDeviceLogin('codex-subscription')).user_code).toBe('ABCD-12345')
    expect((await api.cancelDeviceLogin('codex-subscription')).state).toBe('none')
    expect((await api.startDeviceLogin('codex-subscription')).user_code).toBe('ABCD-12346')
    backend.state.login!.outcome = 'approved'
    expect(await api.deviceLogin('codex-subscription')).toMatchObject({ state: 'approved', account: { state: 'connected' } })
    expect((await api.history()).entries[0]).toMatchObject({ kind: 'account', action: 'signed_in', account: 'Codex subscription' })
    // The link and code are gone once the sign-in is no longer waiting.
    expect((await api.deviceLogin('codex-subscription')).user_code).toBeUndefined()
    expect(await refused(api.startDeviceLogin('openrouter'))).toBe('not_found')
  })

  it('reports a sign-in the provider ended, and the role that waits on it', async () => {
    const { api } = open('codex-signed-out')
    const overview = await api.overview()
    expect(overview.accounts.find(account => account.provider === 'codex-subscription')).toMatchObject({ state: 'sign_in_again', used_by: ['writer'] })
    expect(overview.roles.find(role => role.role === 'writer')).toMatchObject({ state: 'failing', fix: 'account' })
  })

  it('lists only the accounts this install offers', async () => {
    const { api } = open('released')
    expect((await api.accounts()).map(account => account.provider)).toEqual(['openrouter', 'anthropic', 'gemini', 'grok', 'openai'])
    // A vendor's models are its key's own list: none is offered before the key is connected.
    const judge = (await api.roles()).find(role => role.role === 'judge')
    expect(judge?.choices.map(choice => choice.name)).toEqual(['OpenRouter'])
  })
})

describe('models', () => {
  it('keeps a choice being tried when an answer asked for before it arrives after it', async () => {
    const backend = createFakeBackend({ scenario: 'working', now: () => NOW })
    // The page asks again on a timer; this holds one such answer about Judge back until it is let go.
    let hold = false
    let letGo: (() => void) | undefined
    const api = createClient(async (input, init) => {
      const response = await backend.transport(input, init)
      if (hold && input.endsWith('/roles/judge') && (init?.method ?? 'GET') === 'GET') {
        hold = false
        await new Promise<void>(resolve => { letGo = resolve })
      }
      return response
    })
    await api.roles()
    hold = true
    const late = api.roles()
    await vi.waitFor(() => expect(letGo).toBeDefined())
    const choice = choiceOf('google/gemini-2.5-flash')
    expect((await api.draftRole('judge', choice)).config.draft?.choice).toBe(choice)
    letGo!()
    // The late answer was read before the draft existed; the page must still show the draft.
    expect((await late).find(role => role.role === 'judge')?.draft).toMatchObject({ choice, state: 'untested' })
    // And Test tests that draft, not the model in use.
    const tested = await api.testRole('judge')
    expect(tested.config.draft).toMatchObject({ choice, state: 'passed' })
    expect(backend.state.roles.judge.draft?.choice).toBe(choice)
  })

  it('refuses Apply without a passing test, and a failed test changes nothing', async () => {
    const { backend, api } = open('working')
    await api.roles()
    const before = backend.state.roles.writer.applied
    await api.draftRole('writer', choiceOf('sample/fails-its-test'))
    expect(await refused(api.applyRole('writer'))).toBe('test_required')
    const failed = await api.testRole('writer')
    expect(failed.config.draft).toMatchObject({ state: 'failed' })
    expect(failed.message).toContain('incompatible response')
    expect(await refused(api.applyRole('writer'))).toBe('test_required')
    expect(backend.state.roles.writer.applied).toBe(before)
    await api.draftRole('writer', choiceOf('google/gemini-2.5-flash'))
    await api.testRole('writer')
    const applied = await api.applyRole('writer')
    expect(applied.config.applied?.name).toBe('Gemini 2.5 Flash')
    expect(applied.config.draft).toBeUndefined()
    expect(applied.reindex).toBeUndefined()
  })

  it('needs a fresh test: one that passed more than fifteen minutes ago has run out', async () => {
    let time = NOW
    const backend = createFakeBackend({ scenario: 'working', now: () => time })
    const api = createClient(backend.transport)
    await api.roles()
    await api.draftRole('judge', choiceOf('claude-haiku-4-5-20251001'))
    await api.testRole('judge')
    time += 16 * 60_000
    expect((await api.roles()).find(role => role.role === 'judge')?.draft?.state).toBe('expired')
    expect(await refused(api.applyRole('judge'))).toBe('test_required')
  })

  it('tests the model in use by trying it again', async () => {
    const { backend, api } = open('working')
    await api.roles()
    const result = await api.testRole('ranking')
    expect(result.config.draft).toMatchObject({ choice: choiceOf('voyageai/rerank-3'), state: 'passed' })
    expect(backend.requests.filter(request => request.method !== 'GET').map(request => request.path)).toEqual(['/roles/ranking/draft', '/roles/ranking/test'])
  })

  it('re-indexes on a Search change, reports progress, and can be stopped and continued', async () => {
    const { api } = open('working')
    await api.roles()
    await api.draftRole('search', choiceOf('voyageai/voyage-4'))
    await api.testRole('search')
    const applied = await api.applyRole('search')
    expect(applied.reindex).toMatchObject({ state: 'running', model: { name: 'Voyage 4' } })
    const next = await api.reindex()
    expect(next.memories.indexed).toBeGreaterThan(applied.reindex!.memories.indexed)
    expect((await api.changeReindex('cancel')).state).toBe('cancelled')
    // Stopping leaves the applied model alone; continuing picks up where it stopped.
    expect((await api.roles())[0].applied?.name).toBe('Voyage 4')
    const continued = await api.changeReindex('start')
    expect(continued.state).toBe('running')
    expect(continued.memories.indexed).toBeGreaterThanOrEqual(next.memories.indexed)
    let state = continued.state
    for (let read = 0; read < 8 && state === 'running'; read += 1) state = (await api.reindex()).state
    expect(state).toBe('ready')
    expect((await api.history()).entries.slice(0, 4).map(entry => `${entry.kind}/${entry.action}`)).toEqual(['index/started', 'index/cancelled', 'index/started', 'model/applied'])
  })

  it('reaches every project a little after Apply', async () => {
    const { api } = open('connected')
    await api.roles()
    await api.draftRole('ranking', choiceOf('voyageai/rerank-3'))
    await api.testRole('ranking')
    const projects = async () => (await api.roles()).find(role => role.role === 'ranking')!.status.projects
    expect((await api.applyRole('ranking')).config.status.projects.following).toBeLessThan(7)
    await projects()
    expect(await projects()).toEqual({ total: 7, following: 7 })
  })

  it('offers each account with its models, and says which the model rules refuse', async () => {
    const { api } = open('not-allowed')
    const writer = (await api.roles()).find(role => role.role === 'writer')!
    expect(writer.choices.map(choice => [choice.name, choice.connected, choice.flat_rate])).toEqual([['Claude subscription', false, true], ['OpenRouter', true, false]])
    const openrouter = writer.choices.find(choice => choice.provider === 'openrouter')!
    expect(openrouter.models.map(model => [model.name, model.allowed])).toEqual([
      ['Claude Haiku 4.5', false], ['Gemini 2.5 Flash', false], ['Sample model that fails its test', false],
      ['Sample model with no listed price', false],
    ])
    expect(new Set(openrouter.models.map(model => model.refused))).toEqual(new Set(["This memory's model rules closed the address this model is called at. Reopen it in the memory budget."]))
    const search = (await api.roles()).find(role => role.role === 'search')!
    expect(search.choices.flatMap(choice => choice.models).every(model => model.allowed && model.refused === undefined)).toBe(true)
    expect(openrouter.models[0].price).toEqual({ input_usd: 1, output_usd: 5 })
    await api.draftRole('writer', openrouter.models[0].choice)
    expect((await api.testRole('writer')).config.draft).toMatchObject({ state: 'failed', reason: "The model rules do not allow this model's provider." })
  })
})

describe('background work, usage and history', () => {
  it('turns background work on for every project', async () => {
    const { api } = open('background-off')
    const before = await api.overview()
    expect(before.worker).toEqual({ models: 'off', projects: { total: 7, on: 0 } })
    expect(before.reindex.problems[0]).toEqual({ project: 'Global memory', state: 'blocked', reason: 'Background model access is off for this project.' })
    expect(await api.setWorker(true)).toEqual({ models: 'on', projects: { total: 7, on: 7 } })
    expect((await api.overview()).reindex.problems).toEqual([])
  })

  it('counts subscription calls without a price and metered calls in dollars', async () => {
    const { api } = open('working')
    const today = (await api.usage(1)).rows
    expect(today.map(row => row.role)).toEqual([...ROLES])
    expect(today.find(row => row.role === 'judge')?.cost_usd).toBeNull()
    expect(today.find(row => row.role === 'writer')?.cost_usd).toBeCloseTo(0.12, 2)
    expect(await refused(api.usage(91))).toBe('invalid_request')
  })

  it('pages through history, newest first', async () => {
    const { api } = open('working', { pageSize: 3 })
    const first = await api.history()
    expect(first.entries.map(entry => entry.id)).toEqual([7, 6, 5])
    const rest = await api.history(first.older)
    expect(rest.entries.map(entry => entry.id)).toEqual([4, 3, 2])
    expect((await api.history(rest.older)).older).toBeUndefined()
  })
})

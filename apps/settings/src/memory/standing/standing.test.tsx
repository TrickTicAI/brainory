import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { App } from '../../App'
import { createClient } from '../../api/client'
import { createFakeBackend } from '../../fake/backend'
import type { Capabilities, Scope } from '../types'
import { draftProblem, topicKey } from './Standing'

const NOW = Date.UTC(2026, 10, 15, 12)
const scope = (binding: string, type: string, project: string) => ({
  tenant_id: 't1', actor_id: 'a1', authority_id: 'v1', authority_epoch: 1, binding_id: binding, binding_revision: 1, grant_revision: 1,
  repository_id: null, scope_type: type, upstream_owner_id: 'owner', upstream_project_id: project,
  capabilities: ['memory.manage_content', 'memory.manage_clients'], sensitivities: ['normal'], read_only: false,
}) as Scope
const SCOPES: Record<string, Scope> = {
  own: scope('own', 'global_user', 'owner'), alpha: scope('alpha', 'project', 'alpha'), beta: scope('beta', 'project', 'beta'),
}
const FENCE = { policy_epochs: [1, 1, 1], permission_revision: 1, deletion_watermark: 0, mode: 'learn' as const, paused: false }
const OPERATIONS = [
  'GET /api/memory/v1/standing-default', 'PUT /api/memory/v1/standing-default',
  'GET /api/memory/v1/standing-instructions', 'POST /api/memory/v1/standing-instructions',
  'PATCH /api/v1/memory/items/{item_id}',
  'GET /api/memory/v1/owner-rules', 'PUT /api/memory/v1/owner-rules/setting', 'POST /api/memory/v1/owner-rules/sections/{section_id}',
]
const section = (id: string, extra: Record<string, unknown>) => ({
  id, name: id, theme: id, state: 'proposed', proposed_text: `Proposed ${id}.`, members: 3, revision: 1, item: null,
  needs_review: false, withheld: false, review_reasons: [] as { reason: string }[], new_rules: 0, ...extra,
})
const item = (id: string, binding: string, content: string, revision = 2) => ({
  id, title: id, content, summary: '', kind: 'note', status: 'active', confidence: 'high', sensitivity: 'normal', tags: [], pinned: false,
  scope: { type: SCOPES[binding].scope_type, id: SCOPES[binding].upstream_project_id }, created_at: '', updated_at: '', revision,
  durable_instruction: { version: 1, key: `${id}-key`, intent: 'owner_instruction', reason: `Reason for ${id}.`, qualifications: '' },
})

afterEach(() => vi.unstubAllGlobals())

/** A small service: one default and one list per scope, changed by the page's own writes. */
function open(operations = OPERATIONS, scopes = Object.values(SCOPES)) {
  const state = {
    standingDefault: { version: 'memory.standing-default/v1', revision: 0, enabled: false, max_bytes: 8000 },
    items: { own: [item('mem_own', 'own', 'End every report with the next step.')], alpha: [item('mem_alpha', 'alpha', 'Use UTC in logs.')], beta: [] } as Record<string, ReturnType<typeof item>[]>,
    alphaOwnPolicy: true,
    /** The next setting write finds that someone else saved first. */
    staleSetting: false,
    ownerRules: {
      version: 'memory.owner-rules/v1',
      setting: { enabled: false, max_bytes: 4000, revision: 0 },
      themes: [{ name: 'every task', description: 'Always.' }, { name: 'Reporting to the owner', description: 'Reports.' }],
      rules: { total: 307, tagged: 300, untagged: 7, by_save: 0, reviewed: 300, every_task: 7 },
      sections: [
        section('Reporting', { proposed_text: 'End every report with one line.', members: 25 }),
        section('Releases', { state: 'accepted', proposed_text: null, revision: 4, needs_review: true, withheld: true, new_rules: 2,
          item: { id: 'mem_rel', revision: 2, text: 'Tag every release.', designated: true },
          review_reasons: [{ reason: 'member_changed' }, { reason: 'member_erased' }] }),
      ] as Record<string, any>[],
      limits: { max_rules: 12, max_rerank_calls: 4, floor: 0.3 },
    },
  }
  const writes: { method: string; path: string; binding: string | null; body: any; revision?: string; key?: string }[] = []
  const reads: (string | null)[] = []
  window.location.hash = '#/memory/standing?binding=alpha'
  vi.stubGlobal('fetch', vi.fn(async (address: string, init: RequestInit = {}) => {
    const path = address.replace(/^api\/memory\/v1/, '')
    const headers = init.headers as Record<string, string>
    const binding = headers['X-Memory-Binding'] ?? null
    const method = init.method ?? 'GET'
    const body = init.body ? JSON.parse(String(init.body)) : undefined
    if (method !== 'GET') writes.push({ method, path, binding, body, revision: headers['If-Match'],
      ...(path.startsWith('/owner-rules') ? { key: headers['Idempotency-Key'] } : {}) })
    else if (path.startsWith('/owner-rules')) reads.push(binding)
    const reply = (value: unknown) => new Response(JSON.stringify(value))
    if (path === '/bindings') return reply({ items: scopes.map((s) => ({ scope: s, expires_at: Date.now() / 1000 + 3600 })) })
    if (path.startsWith('/owner-rules')) {
      const rules = state.ownerRules
      if (binding !== 'own') return new Response(JSON.stringify({ code: 'capability_denied' }), { status: 403 })
      if (method === 'GET') return reply(rules)
      if (path === '/owner-rules/setting') {
        if (state.staleSetting) rules.setting = { ...rules.setting, revision: rules.setting.revision + 1 }
        state.staleSetting = false
        if (headers['If-Match'] !== `"${rules.setting.revision}"`) return new Response(JSON.stringify({ code: 'revision_conflict' }), { status: 409 })
        rules.setting = { ...body, revision: rules.setting.revision + 1 }
        return reply({ version: rules.version, setting: rules.setting, receipt_id: 'r1' })
      }
      const at = rules.sections.findIndex((x) => `/owner-rules/sections/${x.id}` === path)
      if (rules.sections[at].revision !== body.expected_revision) return new Response(JSON.stringify({ code: 'revision_conflict' }), { status: 409 })
      if (body.action !== 'accept') rules.sections.splice(at, 1)
      else rules.sections[at] = { ...rules.sections[at], state: 'accepted', proposed_text: null, revision: rules.sections[at].revision + 1,
        needs_review: false, withheld: false, review_reasons: [], new_rules: 0, item: { id: 'mem_x', revision: 1, text: body.text, designated: true } }
      return reply({ version: rules.version, section: rules.sections[at] ?? {} })
    }
    if (path === '/controls/capabilities')
      return reply({ scope: SCOPES[binding!], operations, fence: FENCE, expires_at: Date.now() / 1000 + 600, coverage_complete: true } as Capabilities)
    if (path === '/standing-default' && method === 'GET') return reply(state.standingDefault)
    if (path === '/standing-default' && method === 'PUT') {
      state.standingDefault = { ...state.standingDefault, ...body, revision: state.standingDefault.revision + 1 }
      return reply(state.standingDefault)
    }
    if (path === '/standing-instructions' && method === 'GET') {
      const own = binding === 'alpha' && state.alphaOwnPolicy
      return reply({
        scope: { type: SCOPES[binding!].scope_type, id: SCOPES[binding!].upstream_project_id }, truncated: false, items: state.items[binding!],
        delivery: own ? { enabled: false, source: 'project_policy_off' }
          : { enabled: state.standingDefault.enabled, source: state.standingDefault.enabled ? 'account_default' : 'off' },
      })
    }
    if (path === '/standing-instructions' && method === 'POST') {
      const added = { ...item(`mem_new${state.items[binding!].length}`, binding!, body.content, 1), durable_instruction: body.durable_instruction }
      state.items[binding!].push(added)
      return reply({ item: added })
    }
    if (path.startsWith('/items/') && method === 'PATCH') {
      const id = decodeURIComponent(path.slice('/items/'.length))
      const list = state.items[binding!]
      const index = list.findIndex((row) => row.id === id)
      if (body.durable_instruction === null) list.splice(index, 1)
      else list[index] = { ...list[index], content: body.content, durable_instruction: body.durable_instruction, revision: list[index].revision + 1 }
      return reply({ item: list[index] ?? {} })
    }
    return new Response(JSON.stringify({ code: 'coverage_incomplete' }), { status: 503 })
  }))
  const backend = createFakeBackend({ scenario: 'working', now: () => NOW })
  render(<App api={createClient(backend.transport)} pollMs={15} now={() => NOW} embedded={false} />)
  return { state, writes, reads }
}
const row = async (text: string) => (await screen.findByText(text)).closest('li') as HTMLElement

describe('the standing instructions page', () => {
  it('lists every instruction with its scope, whichever project the menu has picked', async () => {
    open()
    // The first page of the file loads the screens' code; under a parallel suite that exceeds the 1 s default.
    await screen.findByRole('heading', { name: 'Instructions (2)' }, { timeout: 15_000 })
    expect(within(await row('End every report with the next step.')).getByText('Every project')).toBeTruthy()
    const alpha = await row('Use UTC in logs.')
    expect(within(alpha).getByText('alpha')).toBeTruthy()
    expect(within(alpha).getByText('Reason for mem_alpha.', { exact: false })).toBeTruthy()
    // Off account-wide; alpha also keeps its own switch, which this page names.
    expect(within(screen.getByRole('heading', { name: 'Delivery' }).closest('section')!).getByText('Off')).toBeTruthy()
    expect(screen.getByText(/keeps its own setting: off/).textContent).toContain('alpha')
  }, 20_000)

  it('turns delivery on for every project with one switch on the owner memory', async () => {
    const { writes } = open()
    fireEvent.click(await screen.findByRole('button', { name: 'Turn on for every project' }))
    await screen.findByText('On for every project')
    expect(writes).toEqual([{ method: 'PUT', path: '/standing-default', binding: 'own', revision: '"0"', body: { enabled: true, max_bytes: 8000 } }])
    // The own-memory instruction is now delivered; alpha's stays held by its own setting.
    expect(within(await row('End every report with the next step.')).queryByText('Not being delivered')).toBeNull()
    expect(within(await row('Use UTC in logs.')).getByText('Not being delivered')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Turn off' }))
    await waitFor(() => expect(writes.at(-1)).toMatchObject({ revision: '"1"', body: { enabled: false } }))
  })

  it('adds an instruction to the chosen scope, then edits and removes it', async () => {
    const { writes } = open()
    fireEvent.click(await screen.findByRole('button', { name: 'Add instruction' }))
    const form = screen.getByRole('form', { name: 'New instruction' })
    // Every project is the default target; the owner may pick one project instead.
    expect((within(form).getByLabelText('Applies to') as HTMLSelectElement).value).toBe('own')
    fireEvent.change(within(form).getByLabelText('Applies to'), { target: { value: 'beta' } })
    fireEvent.change(within(form).getByLabelText('Instruction'), { target: { value: 'Never force-push.' } })
    expect(within(form).getByRole('button', { name: 'Add instruction' })).toHaveProperty('disabled', true)
    fireEvent.change(within(form).getByLabelText('Why'), { target: { value: 'Others share the branch.' } })
    fireEvent.click(within(form).getByRole('button', { name: 'Add instruction' }))
    await screen.findByRole('heading', { name: 'Instructions (3)' })
    expect(writes[0]).toMatchObject({ method: 'POST', path: '/standing-instructions', binding: 'beta',
      body: { content: 'Never force-push.', durable_instruction: { version: 1, intent: 'owner_instruction', reason: 'Others share the branch.', qualifications: '' } } })
    expect(writes[0].body.durable_instruction.key).toMatch(/^never-force-push-[a-z0-9]{6}$/)

    fireEvent.click(within(await row('Never force-push.')).getByRole('button', { name: 'Edit' }))
    const edit = screen.getByRole('form', { name: 'Edit instruction' })
    fireEvent.change(within(edit).getByLabelText('Instruction'), { target: { value: 'Never force-push to main.' } })
    fireEvent.click(within(edit).getByRole('button', { name: 'Save changes' }))
    await waitFor(() => expect(screen.queryByRole('form', { name: 'Edit instruction' })).toBeNull())
    const edited = await row('Never force-push to main.')
    // The topic stays; an edit is a new version of the same instruction.
    expect(writes[1]).toMatchObject({ method: 'PATCH', path: '/items/mem_new0', binding: 'beta', revision: '"1"',
      body: { operation: 'edit', expected_revision: 1, content: 'Never force-push to main.', durable_instruction: { key: writes[0].body.durable_instruction.key } } })

    fireEvent.click(within(edited).getByRole('button', { name: 'Remove' }))
    expect(writes).toHaveLength(2)
    fireEvent.click(within(edited).getByRole('button', { name: 'Confirm remove' }))
    await screen.findByRole('heading', { name: 'Instructions (2)' })
    expect(writes[2]).toMatchObject({ method: 'PATCH', path: '/items/mem_new0', binding: 'beta', revision: '"2"',
      body: { operation: 'edit', expected_revision: 2, durable_instruction: null } })
    expect(screen.queryByText('Never force-push to main.')).toBeNull()
  })

  it('says so when the service does not offer it, and asks for nothing else', async () => {
    const { writes } = open([])
    expect((await screen.findByText(/does not offer standing instructions yet/)).textContent).toContain('Nothing was changed')
    expect(screen.queryByRole('button', { name: 'Add instruction' })).toBeNull()
    expect(writes).toEqual([])
  })
})

describe('owner rules by kind of work', () => {
  const panel = async () => screen.findByRole('region', { name: 'Owner rules by kind of work' })
  const card = async (name: string) => within(await panel()).findByRole('article', { name })

  it('shows the setting, the counts, the kinds of work and the proposed section', async () => {
    open()
    const rules = await panel()
    expect(within(rules).getByText('Off')).toBeTruthy()
    expect(rules.textContent).toContain('307 rules: 300 sorted by kind of work, 7 not sorted yet.')
    expect(within(rules).getByText('every task')).toBeTruthy()
    expect(within(rules).getByText(/Nothing is delivered until you review it/)).toBeTruthy()
    const proposed = await card('Reporting')
    expect((within(proposed).getByLabelText('Proposed text') as HTMLTextAreaElement).value).toBe('End every report with one line.')
    expect(proposed.textContent).toContain('Merges 25 rules')
  })

  it('accepts the edited text with the section revision and an idempotency key', async () => {
    const { writes, state } = open()
    const proposed = await card('Reporting')
    fireEvent.change(within(proposed).getByLabelText('Proposed text'), { target: { value: 'End every report with "Needs you:".' } })
    fireEvent.click(within(proposed).getByRole('button', { name: 'Accept' }))
    await screen.findByText(/Accepted "Reporting"/)
    expect(writes).toEqual([{ method: 'POST', path: '/owner-rules/sections/Reporting', binding: 'own', revision: undefined, key: expect.any(String),
      body: { action: 'accept', expected_revision: 1, text: 'End every report with "Needs you:".' } }])
    expect(writes[0].key).toMatch(/^[0-9a-f-]{36}$/)
    expect(state.ownerRules.sections[0].state).toBe('accepted')
    // The accepted section now starts from what the owner accepted.
    expect((within(await card('Reporting')).getByLabelText('Text sessions get') as HTMLTextAreaElement).value).toBe('End every report with "Needs you:".')
  })

  it('refuses empty or oversized text before sending it', async () => {
    const { writes } = open()
    const proposed = await card('Reporting')
    fireEvent.change(within(proposed).getByLabelText('Proposed text'), { target: { value: '  ' } })
    expect(within(proposed).getByRole('button', { name: 'Accept' })).toHaveProperty('disabled', true)
    fireEvent.change(within(proposed).getByLabelText('Proposed text'), { target: { value: 'é'.repeat(2001) } })
    expect(within(proposed).getByText('The section is longer than 4,000 bytes.')).toBeTruthy()
    expect(within(proposed).getByRole('button', { name: 'Accept' })).toHaveProperty('disabled', true)
    expect(writes).toEqual([])
  })

  it('rejects a proposed section', async () => {
    const { writes } = open()
    fireEvent.click(within(await card('Reporting')).getByRole('button', { name: 'Reject' }))
    await screen.findByText(/Rejected "Reporting"/)
    expect(writes[0]).toMatchObject({ method: 'POST', path: '/owner-rules/sections/Reporting', body: { action: 'reject', expected_revision: 1 } })
    expect(writes[0].body).not.toHaveProperty('text')
    expect(within(await panel()).queryByRole('article', { name: 'Reporting' })).toBeNull()
  })

  it('flags an accepted section that needs review, then records the review or withdraws it', async () => {
    const { writes } = open()
    const accepted = await card('Releases')
    expect(within(accepted).getByText('Needs review')).toBeTruthy()
    expect(within(accepted).getByText('Withheld until reviewed')).toBeTruthy()
    const why = within(accepted).getByRole('list', { name: 'Why it needs review' })
    expect([...why.querySelectorAll('li')].map((li) => li.textContent)).toEqual([
      'A merged rule changed.', 'A merged rule was erased.', '2 new rules with this theme are not in it.'])
    expect((within(accepted).getByLabelText('Text sessions get') as HTMLTextAreaElement).value).toBe('Tag every release.')
    fireEvent.click(within(accepted).getByRole('button', { name: 'Accept again' }))
    await screen.findByText(/Reviewed "Releases"/)
    expect(writes[0]).toMatchObject({ path: '/owner-rules/sections/Releases', body: { action: 'accept', expected_revision: 4, text: 'Tag every release.' } })
    const reviewed = await card('Releases')
    expect(within(reviewed).queryByText('Needs review')).toBeNull()
    fireEvent.click(within(reviewed).getByRole('button', { name: 'Withdraw' }))
    expect(writes).toHaveLength(1)
    fireEvent.click(within(reviewed).getByRole('button', { name: 'Confirm withdraw' }))
    await screen.findByText(/Withdrew "Releases"/)
    expect(writes[1]).toMatchObject({ body: { action: 'withdraw', expected_revision: 5 } })
    expect(writes[1].body).not.toHaveProperty('text')
  })

  it('turns the setting on with the revision it read', async () => {
    const { writes } = open()
    fireEvent.click(within(await panel()).getByRole('button', { name: 'Turn on' }))
    await waitFor(() => expect(within(screen.getByRole('region', { name: 'Owner rules by kind of work' })).getByText('On')).toBeTruthy())
    expect(writes).toEqual([{ method: 'PUT', path: '/owner-rules/setting', binding: 'own', revision: '"0"', key: expect.any(String),
      body: { enabled: true, max_bytes: 4000 } }])
    fireEvent.change(within(await panel()).getByLabelText('Room in each session'), { target: { value: '2000' } })
    fireEvent.click(within(await panel()).getByRole('button', { name: 'Save size' }))
    await waitFor(() => expect(writes[1]).toMatchObject({ revision: '"1"', body: { enabled: true, max_bytes: 2000 } }))
  })

  it('reloads and says so when the setting changed elsewhere', async () => {
    const { writes, reads, state } = open()
    state.staleSetting = true
    fireEvent.click(within(await panel()).getByRole('button', { name: 'Turn on' }))
    const before = reads.length
    // The refusal shows beside the panel's own controls.
    const refusal = await screen.findByText(/This memory changed/)
    expect((await panel()).contains(refusal)).toBe(true)
    expect(writes[0].revision).toBe('"0"')
    expect(state.ownerRules.setting).toMatchObject({ enabled: false, revision: 1 })
    // The page read the current revision again, so the next try goes through.
    await waitFor(() => expect(reads.length).toBeGreaterThan(before))
    await waitFor(() => expect(screen.getByRole('button', { name: 'Turn on' })).toHaveProperty('disabled', false))
    fireEvent.click(within(await panel()).getByRole('button', { name: 'Turn on' }))
    await waitFor(() => expect(writes).toHaveLength(2))
    expect(writes[1].revision).toBe('"1"')
  })

  it('is absent without the owner memory, and no project is asked', async () => {
    const { reads } = open(OPERATIONS, [SCOPES.alpha, SCOPES.beta])
    await screen.findByRole('heading', { name: 'Instructions (1)' })
    expect(screen.queryByRole('region', { name: 'Owner rules by kind of work' })).toBeNull()
    expect(reads).toEqual([])
  })
})

describe('instruction drafts', () => {
  it('needs the instruction and its reason, within the service limits', () => {
    const draft = { binding: 'own', content: 'Use UTC.', reason: 'Ordering.', qualifications: '' }
    expect(draftProblem(draft)).toBeUndefined()
    expect(draftProblem({ ...draft, content: '  ' })).toContain('instruction')
    expect(draftProblem({ ...draft, reason: '' })).toContain('why')
    expect(draftProblem({ ...draft, content: 'é'.repeat(2001) })).toContain('4,000')
  })
  it('makes a topic key the service accepts', () => {
    expect(topicKey('Use UTC — always!', 'abc123')).toBe('use-utc-always-abc123')
    expect(topicKey('שלום', 'abc123')).toBe('instruction-abc123')
    expect(topicKey('x'.repeat(200), 'abc123').length).toBeLessThanOrEqual(80)
  })
})

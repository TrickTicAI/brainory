import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { App } from '../App'
import { createClient } from '../api/client'
import { createFakeBackend, type FakeOptions } from '../fake/backend'
import { choiceOf } from '../fake/catalog'
import { SAMPLE_PASSWORD, SAMPLE_SETUP_CODE, type ScenarioName } from '../fake/scenarios'
import { historySentence } from './History'

const NOW = Date.UTC(2026, 9, 11, 12)

/** The whole site on one starting state, with instant answers and fast polling. */
function open(scenario: ScenarioName, hash = '#/models', options: FakeOptions = {}) {
  window.location.hash = hash
  const backend = createFakeBackend({ scenario, now: () => NOW, ...options })
  const view = render(<App api={createClient(backend.transport)} pollMs={15} now={() => NOW} />)
  return { backend, ...view }
}
const card = (id: string) => screen.findByTestId(id)
const press = (scope: HTMLElement, name: string | RegExp) => fireEvent.click(within(scope).getByRole('button', { name }))
const options = (scope: HTMLElement, label: string) => [...(within(scope).getByLabelText(label) as HTMLSelectElement).options]
const choose = (scope: HTMLElement, label: string, option: string) => {
  const value = options(scope, label).find(candidate => candidate.text === option)?.value
  if (value === undefined) throw new Error(`no option "${option}" in ${label}`)
  fireEvent.change(within(scope).getByLabelText(label), { target: { value } })
}
/** A role card, with its choose-test-apply flow open. */
const edit = async (id: string) => {
  const scope = await card(id)
  const change = within(scope).queryByRole('button', { name: 'Change' })
  if (change) fireEvent.click(change)
  return scope
}
const applyButton = (scope: HTMLElement) => within(scope).getByRole('button', { name: 'Apply to every project' }) as HTMLButtonElement
const statusLine = (scope: HTMLElement, role: string) => within(scope).getByTestId(`status-${role}`).textContent

describe('sign-in', () => {
  it('sets the first password with the setup code, explaining each mistake', async () => {
    open('first-run')
    await screen.findByRole('heading', { name: 'Set your password' })
    const submit = () => fireEvent.click(screen.getByRole('button', { name: 'Set password and open settings' }))
    submit()
    expect((await screen.findByRole('alert')).textContent).toContain('Enter the setup code first.')
    fireEvent.change(screen.getByLabelText('Setup code'), { target: { value: 'WRONG' } })
    fireEvent.change(screen.getByLabelText('New password'), { target: { value: 'too short' } })
    submit()
    expect(screen.getByRole('alert').textContent).toContain('at least 12 characters')
    fireEvent.change(screen.getByLabelText('New password'), { target: { value: 'a long enough password' } })
    fireEvent.change(screen.getByLabelText('New password again'), { target: { value: 'a different password' } })
    submit()
    expect(screen.getByRole('alert').textContent).toContain('not the same')
    fireEvent.change(screen.getByLabelText('New password again'), { target: { value: 'a long enough password' } })
    submit()
    await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('That setup code did not work.'))
    expect(screen.getByRole('alert').textContent).toContain('Ask your agent for a new code')
    fireEvent.change(screen.getByLabelText('Setup code'), { target: { value: SAMPLE_SETUP_CODE } })
    submit()
    await screen.findByText('Memory has no models yet')
  })

  it('signs in, refuses a wrong password in plain words, and signs out', async () => {
    open('signed-out')
    const password = await screen.findByLabelText('Password')
    fireEvent.change(password, { target: { value: 'wrong' } })
    fireEvent.click(screen.getByRole('button', { name: 'Sign in' }))
    expect((await screen.findByRole('alert')).textContent).toContain('That password is not right. Try again.')
    fireEvent.change(screen.getByLabelText('Password'), { target: { value: SAMPLE_PASSWORD } })
    fireEvent.click(screen.getByRole('button', { name: 'Sign in' }))
    await screen.findByText("Memory's models are working")
    fireEvent.click(screen.getByRole('button', { name: 'Sign out' }))
    expect((await screen.findByRole('status')).textContent).toBe('You signed out.')
    expect(screen.queryByTestId('role-search')).toBeNull()
  })

  it('says how long to wait after too many wrong passwords', async () => {
    open('locked')
    fireEvent.change(await screen.findByLabelText('Password'), { target: { value: SAMPLE_PASSWORD } })
    fireEvent.click(screen.getByRole('button', { name: 'Sign in' }))
    expect((await screen.findByRole('alert')).textContent).toBe('Too many wrong tries. Wait 5 minutes, then try again.')
  })

  it('returns to sign-in when the session ends elsewhere', async () => {
    const { backend } = open('working')
    await screen.findByText("Memory's models are working")
    backend.state.signedIn = false
    window.location.hash = '#/history'
    await screen.findByText('You were signed out. Sign in again to continue.')
    expect(screen.getByLabelText('Password')).toBeTruthy()
  })

  it('offers a retry when memory does not answer', async () => {
    const { backend } = open('unreachable')
    expect((await screen.findByRole('alert')).textContent).toContain('Memory could not do that.')
    backend.state.unreachable = false
    fireEvent.click(screen.getByRole('button', { name: 'Try again' }))
    await screen.findByText("Memory's models are working")
  })
})

describe('Models: status of the four roles', () => {
  it('shows one card per role with model, account, state, last success and today', async () => {
    open('working')
    const text = async (role: string) => {
      const scope = await card(`role-${role}`)
      await within(scope).findByText(/today/)
      return scope.textContent
    }
    expect(await text('search')).toContain('SearchWorkingFinds memories by meaning.')
    expect(await text('search')).toContain('Voyage 4 Largethrough OpenRouterChange')
    expect(await text('search')).toContain('$0.05 todaylast ok 2 min agoAll 7 projects use it.')
    // A model the provider lists without a name is shown by its ID.
    expect(await text('ranking')).toContain('voyageai/rerank-3through OpenRouter')
    expect(await text('writer')).toContain('Claude Haiku 4.5through OpenRouter')
    expect(await text('writer')).toContain('last ok 14 min ago')
    expect(await text('judge')).toContain('claude-sonnet-5-5through Claude subscription')
    expect(await text('judge')).toContain('Included todaylast ok 31 min ago')
    expect(screen.getAllByText('Working')).toHaveLength(4)
    expect(screen.getByText("Memory's models are working")).toBeTruthy()
    expect(screen.queryByTestId('background-work')).toBeNull()
    // Each card shows its week of calls; the choose-test-apply flow waits behind Change.
    expect((await card('role-search')).textContent).toMatch(/[\d,]+ calls this week/)
    expect(within(await card('role-search')).queryByLabelText('Account')).toBeNull()
  })

  it("says why a role fails in the service's own sentence and links to the fix", async () => {
    open('failing')
    await screen.findByText('Judge needs attention')
    const judge = await card('role-judge')
    expect(within(judge).getByText('Failing')).toBeTruthy()
    expect(within(judge).getByRole('alert').textContent).toContain('No key is connected for the Claude subscription account.')
    expect(within(judge).getByRole('link', { name: 'Fix Claude subscription in Accounts' }).getAttribute('href')).toBe('#/accounts/claude-subscription')
    // A role with no model opens its flow by itself.
    const ranking = await card('role-ranking')
    expect(ranking.textContent).toContain('Off')
    expect(within(ranking).getByLabelText('Account')).toBeTruthy()
  })

  it('is a three-step checklist until a model is chosen', async () => {
    const first = open('empty')
    const steps = within(await card('checklist')).getAllByRole('listitem')
    expect(steps.map(step => step.dataset.step)).toEqual(['current', 'todo', 'todo'])
    expect(steps.map(step => step.querySelector('strong')?.textContent)).toEqual(['Connect an account', 'Pick models', 'Test and apply'])
    expect(within(steps[0]).getByRole('link', { name: 'Connect an account' }).getAttribute('href')).toBe('#/accounts')
    expect(screen.queryByText("Memory's models are working")).toBeNull()
    first.unmount()
    open('connected')
    const next = within(await card('checklist')).getAllByRole('listitem')
    expect(next.map(step => step.dataset.step)).toEqual(['done', 'current', 'todo'])
    expect(within(next[1]).getByRole('link', { name: 'Pick models' }).getAttribute('href')).toBe('#/models')
  })

  it('says when Codex signed this install out, and signs in again from one button', async () => {
    const { backend } = open('codex-signed-out')
    const lost = await card('signed-out-codex-subscription')
    expect(lost.textContent).toContain('Codex subscription needs you to sign in again')
    expect(lost.textContent).toContain('Writer is waiting')
    const writer = await card('role-writer')
    expect(within(writer).getByRole('alert').textContent).toContain('Codex subscription no longer accepts this sign-in. Sign in again to keep using its models.')
    expect(within(writer).getByRole('link', { name: 'Fix Codex subscription in Accounts' }).getAttribute('href')).toBe('#/accounts/codex-subscription')
    press(lost, 'Sign in again')
    const dialog = await card('device-login')
    expect((await within(dialog).findByTestId('device-code')).textContent).toBe('ABCD-12345')
    backend.state.login!.outcome = 'approved'
    // The card goes as soon as the sign-in is stored; the pop-up stays to say so, then closes by itself.
    await within(dialog).findByText('Signed in. Codex subscription is connected.')
    await waitFor(() => expect(screen.queryByTestId('signed-out-codex-subscription')).toBeNull(), { timeout: 4000 })
    await waitFor(() => expect(screen.queryByTestId('device-login')).toBeNull(), { timeout: 4000 })
    expect((await card('role-writer')).textContent).toContain('WriterWorking')
    window.location.hash = '#/accounts'
    expect((await card('account-codex-subscription')).textContent).toContain('Codex subscriptionConnected')
  })

  it('shows re-index progress while the Search model changes', async () => {
    open('reindexing')
    const progress = await within(await card('work')).findByTestId('reindex-progress')
    expect(progress.textContent).toMatch(/of 5,812 memories, \d of 7 projects done \(\d+%\)\. Search keeps using each project's old index until its new one is ready\./)
    await waitFor(() => expect(screen.queryByTestId('reindex-progress')).toBeNull(), { timeout: 3000 })
  })

  it('says when background work is off, why that matters, and turns it on', async () => {
    const { backend } = open('background-off')
    const work = await card('background-work')
    expect(work.textContent).toContain('Off for every project')
    expect(work.textContent).toContain('nothing is written or re-indexed')
    expect((await screen.findByTestId('reindex-problems')).textContent).toContain('Global memory: Background model access is off for this project.')
    press(work, 'Turn on for every project')
    await waitFor(() => expect(screen.queryByTestId('background-work')).toBeNull())
    expect(backend.state.worker.on).toBe(7)
    expect(backend.state.history[0]).toMatchObject({ kind: 'worker', action: 'opened' })
  })
})

describe('Accounts', () => {
  it('shows an account pause with its reset and waiting work', async () => {
    const { backend } = open('working', '#/accounts')
    backend.state.accounts['claude-subscription'].backgroundPause = { until: '2026-10-15T03:00:00Z', reset_known: true, waiting: 37 }
    const account = await card('account-claude-subscription')
    await waitFor(() => expect(account.textContent).toContain('Background memory work is paused'))
    expect(account.textContent).toContain('Limited until')
    expect(account.textContent).toContain('37 tasks are waiting')
  })

  it('has one card for each account the service offers, and no other', async () => {
    const first = open('working', '#/accounts')
    await card('account-openrouter')
    // The four vendor keys are on every install, with nothing set up on the host.
    expect(screen.getAllByRole('heading', { level: 3 }).map(heading => heading.textContent)).toEqual([
      'OpenRouterConnected', 'Claude subscriptionConnected', 'AnthropicNot connected', 'GeminiNot connected', 'GrokNot connected', 'OpenAINot connected',
    ])
    expect((await card('account-claude-subscription')).textContent).toContain('Setup token')
    expect(screen.queryByTestId('account-codex-subscription')).toBeNull()
    first.unmount()
    open('released', '#/accounts')
    await card('account-openrouter')
    expect(screen.queryByTestId('account-claude-subscription')).toBeNull()
    expect(await card('account-openai')).toBeTruthy()
  })

  it('connects a first key, says it is checked by the first model test, and never shows it again', async () => {
    const { backend } = open('empty', '#/accounts')
    const openrouter = await card('account-openrouter')
    expect(openrouter.textContent).toContain('Not connected')
    // A tile: Connect opens the box, and Connect in it sends.
    expect(openrouter.querySelector('input')).toBeNull()
    press(openrouter, 'Connect')
    press(openrouter, 'Connect')
    expect((await within(openrouter).findByRole('alert')).textContent).toBe('Paste it in the box first.')
    fireEvent.change(within(openrouter).getByLabelText('OpenRouter key'), { target: { value: 'sk-or-secret-0123456789' } })
    press(openrouter, 'Connect')
    expect((await within(openrouter).findByRole('status')).textContent).toBe('Saved. No model uses this account yet, so the key is checked by the first model test. Pick a model that uses this account and test it.')
    await within(openrouter).findByText('Not checked yet')
    expect(openrouter.textContent).toContain('It has not passed a live test yet; the first model test checks it.')
    expect(openrouter.querySelector('input')).toBeNull()
    expect(document.body.innerHTML).not.toContain('sk-or-secret')
    expect(backend.state.accounts.openrouter.connected).toBe(true)
  })

  it('tests, replaces (keeping the old key when the new one is refused) and removes', async () => {
    const { backend } = open('working', '#/accounts')
    const openrouter = await card('account-openrouter')
    press(openrouter, 'Test')
    expect((await within(openrouter).findByRole('status')).textContent).toBe('The stored key works.')
    press(openrouter, 'Replace')
    fireEvent.change(within(openrouter).getByLabelText('OpenRouter key'), { target: { value: 'bad-key' } })
    press(openrouter, 'Test and save')
    expect((await within(openrouter).findByRole('alert')).textContent).toBe('The new key failed its live test. The key in use is unchanged. Check the key and connect again.')
    // The refused key stays in the box to be corrected.
    expect((within(openrouter).getByLabelText('OpenRouter key') as HTMLInputElement).value).toBe('bad-key')
    fireEvent.change(within(openrouter).getByLabelText('OpenRouter key'), { target: { value: 'sk-or-new-0123456789' } })
    press(openrouter, 'Test and save')
    expect((await within(openrouter).findByRole('status')).textContent).toBe('Connected after a passing live test. Every project uses this key on its next call.')
    expect(openrouter.querySelector('input')).toBeNull()

    press(openrouter, 'Remove')
    const confirm = await card('confirm')
    expect(confirm.textContent).toContain('Search, Ranking and Writer use it and will stop working in every project')
    press(confirm, 'Remove')
    await within(openrouter).findByText('Not connected')
    expect(backend.state.accounts.openrouter.connected).toBe(false)
  })

  it('explains that an unused account cannot be tested yet', async () => {
    open('connected', '#/accounts')
    const openrouter = await card('account-openrouter')
    press(openrouter, 'Test')
    expect((await within(openrouter).findByRole('alert')).textContent).toContain('No role uses this account yet, so there is nothing to test it with.')
  })

  it('gives each account the service lists its own way to connect: a key, a setup token or a sign-in', async () => {
    open('every-account', '#/accounts')
    await card('account-openrouter')
    expect(screen.getAllByRole('heading', { level: 3 }).map(heading => heading.textContent)).toEqual([
      'OpenRouterConnected', 'Claude subscriptionConnected', 'Codex subscriptionNot connected',
      'AnthropicNot connected', 'GeminiNot connected', 'GrokNot connected', 'OpenAINot connected',
    ])
    for (const [provider, name] of [['openai', 'OpenAI'], ['gemini', 'Gemini'], ['grok', 'Grok'], ['anthropic', 'Anthropic']]) {
      const vendor = await card(`account-${provider}`)
      expect(vendor.textContent).toContain('API key')
      expect(vendor.textContent).toContain('paid per use')
      press(vendor, 'Connect')
      expect(within(vendor).getByLabelText(`${name} key`)).toBeTruthy()
    }
    const codex = await card('account-codex-subscription')
    expect(codex.querySelector('input')).toBeNull()
    expect(codex.textContent).toContain('Sign in with ChatGPT')
    expect(within(codex).getByRole('button', { name: 'Sign in' })).toBeTruthy()
    // A connected subscription signs in again from the same dialog.
    expect(within(await card('account-claude-subscription')).getByRole('button', { name: 'Sign in again' })).toBeTruthy()
  })

  it('saves a vendor key only when the vendor accepts it', async () => {
    const { backend } = open('every-account', '#/accounts')
    const anthropic = await card('account-anthropic')
    press(anthropic, 'Connect')
    fireEvent.change(within(anthropic).getByLabelText('Anthropic key'), { target: { value: 'bad-key-0123456789' } })
    press(anthropic, 'Connect')
    expect((await within(anthropic).findByRole('alert')).textContent).toBe('The provider did not accept this key, so it was not saved. Check the key and connect again.')
    expect(backend.state.accounts.anthropic.connected).toBe(false)
    fireEvent.change(within(anthropic).getByLabelText('Anthropic key'), { target: { value: 'sk-ant-api-0123456789' } })
    press(anthropic, 'Connect')
    expect((await within(anthropic).findByRole('status')).textContent).toBe('Connected. The provider accepted this key, and every project uses it on its next call. Pick a model that uses this account and test it.')
    await within(anthropic).findByText('Connected')
    expect(document.body.innerHTML).not.toContain('sk-ant-api')
  })

  it('signs in to Codex with a link and a code, and finishes by itself once it is approved', async () => {
    const { backend } = open('every-account', '#/accounts')
    const codex = await card('account-codex-subscription')
    press(codex, 'Sign in')
    const dialog = await card('device-login')
    expect((await within(dialog).findByTestId('device-code')).textContent).toBe('ABCD-12345')
    expect(within(dialog).getByTestId('device-link').getAttribute('href')).toBe('https://auth.openai.com/codex/device')
    expect(dialog.textContent).toContain('Waiting for you to approve. This page finishes by itself.')
    expect(backend.state.accounts['codex-subscription'].connected).toBe(false)
    // The owner approves in their own browser; nothing is pressed here.
    backend.state.login!.outcome = 'approved'
    await within(dialog).findByText('Signed in. Codex subscription is connected.')
    await within(codex).findByText('Connected')
    await waitFor(() => expect(screen.queryByTestId('device-login')).toBeNull(), { timeout: 4000 })
    expect(within(codex).getByRole('button', { name: 'Sign in again' })).toBeTruthy()
    expect(within(codex).getByRole('button', { name: 'Remove' })).toBeTruthy()
  })

  it('signs in to Claude with a link and a pasted code, in the same three steps as Codex', async () => {
    const { backend } = open('empty', '#/accounts')
    const claude = await card('account-claude-subscription')
    press(claude, 'Sign in')
    const dialog = await card('device-login')
    const link = await within(dialog).findByTestId('device-link')
    expect(link.getAttribute('href')).toMatch(/^https:\/\/claude\.com\//)
    expect(within(dialog).getAllByRole('listitem').map(step => step.textContent)).toEqual(['1. Open Claude', '2. Paste the code', '3. Done'])
    // The code box waits until Claude is opened.
    expect((within(dialog).getByLabelText(/Paste the code Claude shows/) as HTMLInputElement).disabled).toBe(true)
    fireEvent.click(link)
    const box = within(dialog).getByLabelText(/Paste the code Claude shows/)
    fireEvent.change(box, { target: { value: 'bad-code' } })
    fireEvent.click(within(dialog).getByRole('button', { name: 'Connect' }))
    expect((await within(dialog).findByRole('alert')).textContent).toBe('Claude did not accept that code. Start the sign-in again and paste the newest code.')
    expect(backend.state.accounts['claude-subscription'].connected).toBe(false)
    press(dialog, 'Start again')
    fireEvent.click(await within(dialog).findByTestId('device-link'))
    fireEvent.change(within(dialog).getByLabelText(/Paste the code Claude shows/), { target: { value: 'abc123#state' } })
    fireEvent.click(within(dialog).getByRole('button', { name: 'Connect' }))
    await within(dialog).findByText(/Signed in\. Claude subscription is connected\./)
    expect(backend.state.accounts['claude-subscription'].connected).toBe(true)
    expect(backend.requests.filter(request => request.path === '/accounts/claude-subscription/login').map(request => request.method)).toEqual(['POST', 'PUT', 'POST', 'PUT'])
    // The code went to the service only, and nothing secret is on the page.
    expect(document.body.innerHTML).not.toContain('abc123')
    await waitFor(() => expect(screen.queryByTestId('device-login')).toBeNull(), { timeout: 4000 })
  })

  it('keeps pasting a setup token as the fallback', async () => {
    const { backend } = open('empty', '#/accounts')
    press(await card('account-claude-subscription'), 'Sign in')
    const dialog = await card('device-login')
    await within(dialog).findByTestId('device-link')
    press(dialog, 'Have a setup token already? Paste it instead')
    const paste = await card('paste-token')
    fireEvent.change(within(paste).getByLabelText('Claude subscription token'), { target: { value: 'sk-ant-oat01-synthetic-0123456789' } })
    press(paste, 'Test and save')
    await within(paste).findByRole('status')
    expect(backend.state.accounts['claude-subscription'].connected).toBe(true)
    expect(backend.state.claudeLogin).toBeUndefined()
    expect(document.body.innerHTML).not.toContain('sk-ant-oat01')
  })

  it('offers a new code when one runs out, and cancels the sign-in when the pop-up is closed', async () => {
    const { backend } = open('every-account', '#/accounts')
    press(await card('account-codex-subscription'), 'Sign in')
    const dialog = await card('device-login')
    await within(dialog).findByTestId('device-code')
    backend.state.login!.outcome = 'expired'
    expect((await within(dialog).findByRole('alert')).textContent).toBe('The code ran out before it was approved. Get a new code and try again.')
    expect(within(dialog).queryByTestId('device-code')).toBeNull()
    press(dialog, 'Get a new code')
    await waitFor(() => expect(within(dialog).getByTestId('device-code').textContent).toBe('ABCD-12346'))
    press(dialog, 'Cancel')
    await waitFor(() => expect(backend.state.login).toBeUndefined())
    expect(screen.queryByTestId('device-login')).toBeNull()
    expect(backend.requests.filter(request => request.path === '/accounts/codex-subscription/login').map(request => request.method)).toContain('DELETE')
    expect(backend.state.accounts['codex-subscription'].connected).toBe(false)
  })
})

describe('Models', () => {
  it('keeps Apply off until the chosen model passes its test', async () => {
    const { backend } = open('working', '#/models')
    const writer = await edit('role-writer')
    expect(applyButton(writer).disabled).toBe(true)
    expect(statusLine(writer, 'writer')).toBe('This is the model in use. Test checks that it still answers.')
    choose(writer, 'Model', 'Sample model that fails its test')
    await within(writer).findByText('Not applied yet')
    expect(statusLine(writer, 'writer')).toBe("Not tested yet. Test makes a real call for each of this role's jobs.")
    expect(applyButton(writer).disabled).toBe(true)
    press(writer, 'Test')
    await waitFor(() => expect(within(writer).getByRole('alert').textContent).toBe('The provider returned an incompatible response. Review the model revision or adapter. Nothing in use was changed.'))
    expect(statusLine(writer, 'writer')).toBe('The test failed, so Apply stays off.')
    expect(applyButton(writer).disabled).toBe(true)
    expect(within(writer).getByTestId('in-use-writer').textContent).toContain('Claude Haiku 4.5 through OpenRouter')
    choose(writer, 'Model', 'Gemini 2.5 Flash')
    await waitFor(() => expect(statusLine(writer, 'writer')).toContain('Not tested yet.'))
    expect(applyButton(writer).disabled).toBe(true)
    press(writer, 'Test')
    await waitFor(() => expect(statusLine(writer, 'writer')).toBe('Test passed just now. Apply turns it on for every project.'))
    expect(applyButton(writer).disabled).toBe(false)
    fireEvent.click(applyButton(writer))
    expect((await within(writer).findByRole('status')).textContent).toBe('Applied. Every project follows within a minute.')
    expect(backend.state.roles.writer.applied).toBe(choiceOf('google/gemini-2.5-flash'))
    expect(applyButton(writer).disabled).toBe(true)
    // The count of projects using it rises to all of them by itself.
    await waitFor(() => expect(within(writer).getByTestId('projects-writer').textContent).toBe('All 7 projects use it.'))
  })

  it('discards a choice being tried, back to the model in use', async () => {
    const { backend } = open('working', '#/models')
    const judge = await edit('role-judge')
    choose(judge, 'Model', 'claude-haiku-4-5-20251001')
    await within(judge).findByText('Not applied yet')
    press(judge, 'Discard')
    await waitFor(() => expect(within(judge).queryByText('Not applied yet')).toBeNull())
    expect(backend.state.roles.judge.draft?.choice).toBe(backend.state.roles.judge.applied)
    expect(applyButton(judge).disabled).toBe(true)
  })

  it('picks an account first, then a model that account offers, with its price', async () => {
    open('working', '#/models')
    const judge = await edit('role-judge')
    expect(judge.textContent).toContain('Costs included in the subscription.')
    expect(judge.textContent).toContain('A subscription: calls are included, not billed per use.')
    choose(judge, 'Account', 'OpenRouter')
    expect(statusLine(judge, 'judge')).toBe('Pick a model.')
    expect((within(judge).getByRole('button', { name: 'Test' }) as HTMLButtonElement).disabled).toBe(true)
    choose(judge, 'Model', 'Gemini 2.5 Flash')
    await within(judge).findByText('Costs $0.30 per million tokens in, $2.50 out.')
    const search = await edit('role-search')
    expect(options(search, 'Account').map(option => option.text)).toEqual(['OpenRouter'])
    expect(search.textContent).toContain('Only models this release was tuned for are listed.')
    expect(search.textContent).toContain('Costs $0.12 per million tokens.')
    // The provider lists no price for Ranking, and none is kept here.
    expect((await edit('role-ranking')).textContent).toContain('Billed by OpenRouter at its own prices. A spending limit is set on the key, at OpenRouter.')
  })

  it('offers, tests and applies a model its provider lists without a price', async () => {
    const { backend } = open('working', '#/models')
    const writer = await edit('role-writer')
    choose(writer, 'Account', 'OpenRouter')
    choose(writer, 'Model', 'Sample model with no listed price')
    await within(writer).findByText('Billed by OpenRouter at its own prices. A spending limit is set on the key, at OpenRouter.')
    await waitFor(() => expect(statusLine(writer, 'writer')).toContain('Not tested yet.'))
    press(writer, 'Test')
    await waitFor(() => expect(statusLine(writer, 'writer')).toContain('Apply turns it on for every project.'))
    fireEvent.click(applyButton(writer))
    await waitFor(() => expect(backend.state.roles.writer.applied).toBe(choiceOf('sample/no-listed-price')))
    // Nothing on the page offers a spending limit of the service's own.
    expect(document.body.textContent).not.toMatch(/spending rules|spend policy|hourly/i)
  })

  it("offers a newly connected account's models for Writer and Judge, and applies one after its test", async () => {
    const { backend } = open('every-account', '#/accounts')
    const anthropic = await card('account-anthropic')
    press(anthropic, 'Connect')
    fireEvent.change(within(anthropic).getByLabelText('Anthropic key'), { target: { value: 'sk-ant-api-0123456789' } })
    press(anthropic, 'Connect')
    await within(anthropic).findByText('Connected')
    window.location.hash = '#/models'
    const writer = await edit('role-writer')
    // Only connected accounts can be picked: Codex and the other vendors are not connected.
    expect(options(writer, 'Account').map(option => option.text)).toEqual(['Anthropic', 'Claude subscription', 'OpenRouter'])
    expect(options(await edit('role-search'), 'Account').map(option => option.text)).toEqual(['OpenRouter'])
    choose(writer, 'Account', 'Anthropic')
    choose(writer, 'Model', 'Claude Haiku 5.5')
    await within(writer).findByText('Billed by Anthropic at its own prices. A spending limit is set on the key, at Anthropic.')
    await waitFor(() => expect(statusLine(writer, 'writer')).toContain('Not tested yet.'))
    expect(applyButton(writer).disabled).toBe(true)
    press(writer, 'Test')
    await waitFor(() => expect(statusLine(writer, 'writer')).toContain('Apply turns it on for every project.'))
    fireEvent.click(applyButton(writer))
    await waitFor(() => expect(within(writer).getByTestId('in-use-writer').textContent).toContain('Claude Haiku 5.5 through Anthropic'))
    expect(backend.state.roles.writer.applied).toBe('anthropic-generation.4d5e6f708192')
  })

  it("lists a Codex sign-in's models as included in the subscription", async () => {
    const { backend } = open('every-account', '#/accounts')
    press(await card('account-codex-subscription'), 'Sign in')
    await within(await card('device-login')).findByTestId('device-code')
    backend.state.login!.outcome = 'approved'
    await within(await card('account-codex-subscription')).findByText('Connected')
    window.location.hash = '#/models'
    const judge = await edit('role-judge')
    choose(judge, 'Account', 'Codex subscription')
    expect(options(judge, 'Model').map(option => option.text)).toEqual(['Choose a model', 'GPT-5.5', 'GPT-6 Sol'])
    choose(judge, 'Model', 'GPT-6 Sol')
    await within(judge).findByText('Costs included in the subscription.')
  })

  it('warns that changing the Search model re-indexes every memory, then shows progress', async () => {
    open('working', '#/models')
    const search = await edit('role-search')
    expect(search.textContent).not.toContain('re-indexes every memory')
    choose(search, 'Model', 'Voyage 4')
    expect((await within(search).findByRole('status')).textContent).toContain('Changing the Search model re-indexes every memory. Search keeps using the old index until the new one is ready')
    press(search, 'Test')
    await waitFor(() => expect(applyButton(search).disabled).toBe(false))
    fireEvent.click(applyButton(search))
    const confirm = await card('confirm')
    expect(confirm.textContent).toContain('Re-index every memory?')
    expect(confirm.textContent).toContain('Switching Search to Voyage 4 indexes every memory again.')
    press(confirm, 'Apply and re-index')
    // Progress shows under Search index, below the four roles.
    const progress = await within(await card('work')).findByTestId('reindex-progress')
    expect(progress.textContent).toMatch(/of 5,812 memories/)
    await waitFor(() => expect(screen.queryByTestId('reindex-progress')).toBeNull(), { timeout: 3000 })
  })

  it('lets a running re-index be stopped and continued, losing nothing', async () => {
    // Each fake-backend read advances indexing. Exercise the mutation responses
    // without background polls racing the Stop/Continue assertions.
    vi.spyOn(globalThis, 'setInterval').mockImplementation(() => 0 as unknown as ReturnType<typeof setInterval>)
    const { backend } = open('reindexing', '#/models', {})
    const search = await edit('role-search')
    press(await within(search).findByRole('button', { name: 'Stop' }).then(() => search), 'Stop')
    const confirm = await card('confirm')
    expect(confirm.textContent).toContain('Projects that already switched keep the new index. The others keep their old one. Nothing is removed')
    press(confirm, 'Stop the re-index')
    await within(search).findByText('The re-index was stopped')
    expect(screen.queryByTestId('reindex-progress')).toBeNull()
    expect(backend.state.index.state).toBe('cancelled')
    expect(backend.state.roles.search.applied).toBe(choiceOf('voyageai/voyage-4-large'))
    press(search, 'Continue')
    await within(await card('work')).findByTestId('reindex-progress')
  })

  it('sends the owner to Accounts when no account that offers the role is connected', async () => {
    open('empty', '#/models')
    const writer = await edit('role-writer')
    expect(writer.textContent).toContain('Connect an account first')
    expect(writer.textContent).toContain('Writer models come from Claude subscription or OpenRouter. Connect one, then choose a model here.')
    expect(within(writer).getByRole('link', { name: 'Open Accounts' }).getAttribute('href')).toBe('#/accounts')
    expect(within(writer).queryByRole('button', { name: 'Apply to every project' })).toBeNull()
  })

  it("says in the service's sentence why an account's models stay refused", async () => {
    open('not-allowed', '#/models')
    const writer = await edit('role-writer')
    choose(writer, 'Account', 'OpenRouter')
    expect(options(writer, 'Model').map(option => [option.text, option.disabled])).toEqual([
      ['Choose a model', false], ['Claude Haiku 4.5 (not allowed here)', true], ['Gemini 2.5 Flash (not allowed here)', true], ['Sample model that fails its test (not allowed here)', true],
      ['Sample model with no listed price (not allowed here)', true],
    ])
    expect(within(writer).getByRole('status').textContent).toBe("OpenRouter's models for Writer cannot be tested or applied here. This memory's model rules closed the address this model is called at. Reopen it in the memory budget.")
    expect((await edit('role-search')).textContent).not.toContain('model rules')
  })

  it('shows why a role in use is failing', async () => {
    open('failing', '#/models')
    const judge = await edit('role-judge')
    expect(within(judge).getByRole('alert').textContent).toContain('No key is connected for the Claude subscription account.')
    expect(within(judge).getByRole('link', { name: 'Fix Claude subscription in Accounts' })).toBeTruthy()
    // Its account is not connected, so there is nothing to pick from until it is.
    expect(options(judge, 'Account').map(option => option.text)).toEqual(['Choose an account', 'OpenRouter'])
  })
})

describe('Usage and History', () => {
  it('shows calls, failures and metered cost per role and per day, read-only', async () => {
    open('working', '#/usage')
    const byRole = await card('usage-by-role')
    const rows = within(byRole).getAllByRole('row').map(row => [...row.children].map(cell => cell.textContent))
    expect(rows[0]).toEqual(['Role', 'Calls', 'Failures', 'Limit refusals', 'Metered cost'])
    expect(rows.slice(1).map(row => row[0])).toEqual(['Search', 'Ranking', 'Writer', 'Judge', 'All roles'])
    expect(rows[4][4]).toBe('Included')
    expect(rows[1][4]).toMatch(/^\$\d+\.\d\d$/)
    const byDay = await card('usage-by-day')
    expect(within(byDay).getAllByRole('row')).toHaveLength(15)
    expect(within(byDay).getAllByRole('row')[1].textContent).toContain('Today')
    fireEvent.click(within(byDay).getByRole('radio', { name: 'Judge' }))
    expect(within(byDay).getAllByRole('row')[1].lastElementChild?.textContent).toBe('Included')
    fireEvent.click(screen.getByRole('radio', { name: '30 days' }))
    await waitFor(() => expect(within(screen.getByTestId('usage-by-day')).getAllByRole('row')).toHaveLength(31))
    const main = screen.getByRole('main')
    expect(main.querySelectorAll('input, select, textarea')).toHaveLength(0)
    // Read only: the one button shows the chart as a table.
    expect(within(main).getAllByRole('button').map(button => button.textContent)).toEqual(['Table'])
    expect(main.textContent).toContain('To limit spending, set a limit on the key at your provider.')
  })

  it('gives jobs outside the four roles their own line, and says when a cost was not reported', async () => {
    const { backend } = open('working', '#/usage')
    await card('usage-by-role')
    backend.state.usage.push({ day: '2026-10-11', role: 'other', calls: 4, failed: 0, metered_microusd: 0, flat_rate_calls: 0, unknown_cost_calls: 3 })
    fireEvent.click(screen.getByRole('radio', { name: '7 days' }))
    await within(await card('usage-by-role')).findByText('Other memory jobs')
    expect(screen.getByRole('status').textContent).toContain('The provider reported no cost for 3 calls, so the real total can be higher.')
  })

  it('shows unsent refusals on a day with no provider calls', async () => {
    const { backend } = open('empty', '#/usage')
    await screen.findByText('No model calls in this period')
    backend.state.usage.push({ day: '2026-10-11', role: 'search', calls: 0, failed: 0,
      concurrency_refusals: 3, hourly_refusals: 2, spend_refusals: 1,
      metered_microusd: 0, flat_rate_calls: 0, unknown_cost_calls: 0 })
    fireEvent.click(screen.getByRole('radio', { name: '7 days' }))
    const byRole = await card('usage-by-role')
    const search = within(byRole).getAllByRole('row')[1]
    expect([...search.children].map(cell => cell.textContent)).toEqual(['Search', '0', '0', '6', '–'])
    const byDay = await card('usage-by-day')
    expect(within(byDay).getAllByRole('row')[1].textContent).toContain('6')
    expect(historySentence({ id: 1, at: '', actor: 'owner', kind: 'limits', subject: 'account', action: 'raised' }))
      .toBe('Raised call limits for every existing policy in the account')
  })

  it('says what to do when there is no usage or history yet', async () => {
    const usage = open('empty', '#/usage')
    expect((await screen.findByText('No model calls in this period')).parentElement?.textContent).toContain("Usage shows up here after memory's first model call.")
    usage.unmount()
    open('empty', '#/history')
    expect((await screen.findByText('No changes yet')).parentElement?.textContent).toContain('Connecting an account or applying a model adds a line here.')
    expect(screen.getByRole('link', { name: 'Open Accounts' })).toBeTruthy()
  })

  it('lists who changed what, and when, newest first', async () => {
    open('working', '#/history')
    const history = await card('history')
    const lines = [...history.querySelectorAll('.st-row')].map(row => row.querySelector('.st-tl-words')?.textContent)
    expect(lines).toEqual([
      'Judge now uses claude-sonnet-5-5Owner · 2 days ago',
      'Replaced the saved key for Claude subscriptionOwner · 2 days ago',
      'Writer now uses anthropic/claude-haiku-4.5Owner · 4 days ago',
      'Turned background work onAn agent · 8 days ago',
      'Ranking now uses voyageai/rerank-3An agent · 8 days ago',
      'Search now uses voyageai/voyage-4-largeAn agent · 8 days ago',
      'Connected OpenRouterAn agent · 8 days ago',
    ])
    // Grouped by day, newest first.
    expect([...history.querySelectorAll('h4')].map(day => day.textContent)).toEqual(['Friday, 9 Oct 2026', 'Wednesday, 7 Oct 2026', 'Saturday, 3 Oct 2026'])
    expect(within(history).queryByRole('button')).toBeNull()
  })

  it('names the account the model rules were opened for, not the model that asked', async () => {
    const backend = createFakeBackend({ scenario: 'working', now: () => NOW })
    const entry = { actor: { id: 'owner', kind: 'owner' }, changed_at: new Date(NOW).toISOString(), action: 'admitted' }
    backend.state.history.unshift(
      { ...entry, id: 902, kind: 'model', subject: 'ranking', detail: { model: 'local/reranker', account: null } },
      { ...entry, id: 901, kind: 'model', subject: 'writer', detail: { model: 'fixture/fails-its-test', account: 'openrouter' } },
      { ...entry, id: 900, kind: 'account', subject: 'openrouter', detail: {} },
    )
    const page = await createClient(backend.transport).history()
    expect(page.entries.slice(0, 3).map(historySentence)).toEqual([
      'Model rules now allow a new address for Ranking',
      'Model rules now allow OpenRouter for Writer',
      'Model rules now allow checking a key with OpenRouter',
    ])
  })

  it('says until when a CLI release check was rate limited', async () => {
    const backend = createFakeBackend({ scenario: 'working', now: () => NOW })
    const entry = { actor: { id: '00000000-0000-0000-0000-000000000000', kind: 'system' }, changed_at: new Date(NOW).toISOString(), kind: 'account', subject: 'codex-subscription', action: 'cli_check_rate_limited' }
    backend.state.history.unshift(
      { ...entry, id: 911, detail: { until: null, retry_at: '2026-10-16T01:31:00Z' } },
      { ...entry, id: 910, detail: { until: '2026-10-16T01:30:00Z', retry_at: '2026-10-16T01:31:00Z' } },
    )
    const page = await createClient(backend.transport).history()
    expect(page.entries.slice(0, 2).map(historySentence)).toEqual([
      'Codex release checks were rate limited',
      'Codex release checks were rate limited until 01:30 UTC on 16 Oct 2026',
    ])
  })

  it('shows older changes on request', async () => {
    open('working', '#/history', { pageSize: 3 })
    const history = await card('history')
    expect(history.querySelectorAll('.st-row')).toHaveLength(3)
    press(history, 'Show older changes')
    await waitFor(() => expect(history.querySelectorAll('.st-row')).toHaveLength(6))
    press(history, 'Show older changes')
    await waitFor(() => expect(history.querySelectorAll('.st-row')).toHaveLength(7))
    expect(within(history).queryByRole('button')).toBeNull()
  })
})

/** Five groups: Home; Memory; Health; Models; Settings. */
const MENU = [
  ['Home', '#/memory/overview'],
  ['Library', '#/memory/library'], ['Review', '#/memory/review'], ['Standing instructions', '#/memory/standing'], ['Graph', '#/memory/graph'], ['Ask memory', '#/memory/recall'],
  ['Health', '#/memory/health'], ['Quality', '#/memory/health?record=quality'],
  ['Models', '#/models'], ['Accounts', '#/accounts'], ['Usage', '#/usage'], ['History', '#/history'],
  ['Connected agents', '#/memory/clients'], ['Capture & privacy', '#/memory/privacy'], ['Storage & recovery', '#/memory/backups'], ['Your data', '#/memory/data'],
]

describe('the frame', () => {
  it('has a left menu with every page, and a light and dark theme', async () => {
    open('working')
    const menu = await screen.findByRole('navigation', { name: 'Memory pages' })
    expect(within(menu).getAllByRole('link').map(link => [link.textContent, link.getAttribute('href')])).toEqual(MENU)
    expect(within(menu).getByRole('link', { name: 'Models' }).getAttribute('aria-current')).toBe('page')
    // The old models overview lands on Models.
    window.location.hash = '#/overview'
    await waitFor(() => expect(window.location.hash).toBe('#/models'))
    fireEvent.click(screen.getByRole('radio', { name: 'Light' }))
    expect(document.documentElement.dataset.themeKind).toBe('light')
    fireEvent.click(screen.getByRole('radio', { name: 'Dark' }))
    expect(document.documentElement.dataset.themeKind).toBe('dark')
    expect(window.localStorage.getItem('memory-settings-theme')).toBe('dark')
  })
})


describe('managed CLI versions', () => {
  it('shows a refused newer version, changes policy and records the change in History', async () => {
    const { backend } = open('every-account', '#/accounts')
    const account = await card('account-codex-subscription')
    await within(account).findByText(/Version 1.0.0 is in use/)
    expect(within(account).getByText(/Last attempt/).textContent).toContain('Next attempt')
    expect(within(account).getByText(/Last attempt/).textContent).toMatch(/\d{2}:\d{2} UTC/)
    expect((await within(account).findByText(/Version 1.1.0 was refused/)).textContent).toContain('structured-output')
    choose(account, 'codex-subscription version policy', 'Stay on a chosen version')
    fireEvent.change(within(account).getByLabelText('codex-subscription chosen version'), { target: { value: '1.0.0' } })
    press(account, 'Save version policy')
    await waitFor(() => expect(backend.state.history[0].action).toBe('cli_policy_changed'))
    expect(backend.state.history[0].detail.policy).toEqual({ mode: 'stay', version: '1.0.0' })
    choose(account, 'codex-subscription version policy', 'Follow latest')
    press(account, 'Save version policy')
    await waitFor(() => expect(backend.state.history[0].detail.policy).toEqual({ mode: 'follow_latest' }))
    fireEvent.click(screen.getByRole('link', { name: 'History' }))
    await screen.findByText('Set Codex subscription to follow the latest qualified CLI version')
    await screen.findByText('Set Codex subscription to stay on CLI version 1.0.0')
  })
})


describe('background fallback', () => {
  it('explains enabled but inapplicable credential pins for each judge surface', async () => {
    window.location.hash = '#/models'
    const backend = createFakeBackend({ scenario: 'working', now: () => NOW })
    const transport: typeof backend.transport = async (path, init) => {
      if (String(path).endsWith('/roles/judge/fallback')) return new Response(JSON.stringify({
        contract: 'memory.background-fallback.v1', revision: 1, attempts: [], configurations: [{
          surface: 'memory.usefulness_judge', enabled: true, applicable: false, state: 'primary_changed',
          reason: 'primary_credential_changed', primary: { model: 'primary' }, backup: { model: 'backup' },
        }],
      }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      return backend.transport(path, init)
    }
    render(<App api={createClient(transport)} pollMs={15000} now={() => NOW} />)
    const backup = await screen.findByTestId('fallback-judge')
    await waitFor(() => expect(backup.textContent).toContain('not applicable'))
    expect(backup.textContent).toContain('primary account reference changed')
    expect(backup.textContent).toContain('memory.usefulness_judge')
  })

  it('keeps the primary and requires a tested backup, then disables it', async () => {
    const { backend } = open('working')
    const judge = await edit('role-judge')
    const backup = await screen.findByTestId('fallback-judge')
    expect(backup.textContent).toContain('Disabled')
    expect((within(backup).getByRole('button', { name: 'Use tested choice as backup' }) as HTMLButtonElement).disabled).toBe(true)
    const primary = backend.state.roles.judge.applied
    choose(judge, 'Account', 'OpenRouter')
    choose(judge, 'Model', 'Gemini 2.5 Flash')
    await waitFor(() => expect(backend.state.roles.judge.draft?.choice).toBe(choiceOf('google/gemini-2.5-flash')))
    press(judge, 'Test')
    await waitFor(() => expect(backend.state.roles.judge.draft?.state).toBe('passed'))
    press(backup, 'Use tested choice as backup')
    await within(backup).findByRole('button', { name: 'Disable backup' })
    expect(backup.textContent).toContain('standby')
    expect(backend.state.roles.judge.applied).toBe(primary)
    press(backup, 'Disable backup')
    await waitFor(() => expect(backup.textContent).toContain('Disabled'))
    expect(backend.state.roles.judge.applied).toBe(primary)
  })
})

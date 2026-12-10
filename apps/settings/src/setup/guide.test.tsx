import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { App } from '../App'
import { createClient, type Transport } from '../api/client'
import { createFakeBackend } from '../fake/backend'
import { choiceOf } from '../fake/catalog'
import {
  SAMPLE_CERTIFICATE, SAMPLE_CERTIFICATE_KEY, SAMPLE_HOST, SAMPLE_INSTALL_CODE, SAMPLE_PASSWORD, SAMPLE_SETUP_CODE, type ScenarioName,
} from '../fake/scenarios'

const NOW = Date.UTC(2026, 9, 12, 12)

function open(scenario: ScenarioName, hash = '') {
  window.location.hash = hash
  let now = NOW
  const backend = createFakeBackend({ scenario, now: () => now })
  // An overview can answer slower than the guide polls, as on a busy machine.
  const slow = { overviewMs: 0 }
  const transport: Transport = async (input, init) => {
    const reply = await backend.transport(input, init)
    if (slow.overviewMs && new URL(input, 'http://site').pathname.endsWith('/overview')) {
      await new Promise(resolve => setTimeout(resolve, slow.overviewMs))
    }
    return reply
  }
  const view = render(<App api={createClient(transport)} pollMs={15} now={() => now} />)
  return { backend, slow, later: (ms: number) => { now += ms }, ...view }
}
const type = (label: string | RegExp, value: string) => fireEvent.change(screen.getByLabelText(label), { target: { value } })
const press = (name: string | RegExp) => fireEvent.click(screen.getByRole('button', { name }))
/** The steps in the rail as `[label, state]`. */
const rail = () => within(screen.getByRole('navigation', { name: 'Setup steps' })).getAllByRole('link').map(link => [link.dataset.step, link.dataset.state])
const go = (step: string) => { window.location.hash = `#/setup/${step}`; fireEvent(window, new HashChangeEvent('hashchange')) }
const next = () => fireEvent.click(screen.getByTestId('continue'))

/** A prepared new install with the password just set: the guide is open on its first unfinished step. */
async function signedInGuide(scenario: ScenarioName = 'new-install') {
  const opened = open(scenario)
  await screen.findByRole('heading', { name: 'Set up Memory' })
  type('Setup code', SAMPLE_SETUP_CODE)
  type('New password', SAMPLE_PASSWORD)
  type('New password again', SAMPLE_PASSWORD)
  press('Set password and continue')
  await screen.findByRole('navigation', { name: 'Setup steps' })
  // The first step is on screen once the guide has read what is already set up.
  await screen.findByTestId('continue')
  return opened
}

describe('before sign-in', () => {
  it('says what a new install is missing and the one command that fixes it', async () => {
    const { backend } = open('not-prepared')
    const panel = await screen.findByTestId('not-ready')
    expect(panel.textContent).toContain('This install has no owner yet.')
    expect(within(panel).getByTestId('command').textContent).toBe('memory-service first-run')
    expect(screen.queryByLabelText('Setup code')).toBeNull()

    // The owner runs the command, then asks again: the password step opens.
    backend.state.setup.account = true
    press('Try again')
    await screen.findByLabelText('Setup code')
    expect(screen.getByText(/Step 1 of 6/)).toBeTruthy()
  })

  it('tells a database that is down from one that was never prepared', async () => {
    const { backend } = open('new-install')
    await screen.findByLabelText('Setup code')
    backend.state.setup.database = 'unavailable'
    window.location.hash = '#/x'
    const second = open('new-install')
    second.backend.state.setup.database = 'unavailable'
    const panels = await screen.findAllByTestId('not-ready')
    const panel = panels[panels.length - 1]
    await waitFor(() => expect(panel.textContent).toContain('cannot reach its database'))
    expect(within(panel).queryByTestId('command')).toBeNull()
    second.backend.state.setup.database = 'needs_update'
    fireEvent.click(within(panel).getByRole('button', { name: 'Try again' }))
    await waitFor(() => expect(panel.textContent).toContain('has not been prepared for this version'))
    expect(within(panel).getByTestId('command').textContent).toBe('memory-service first-run')
  })

  it('explains a refused setup code without assuming an agent did the install', async () => {
    open('new-install')
    await screen.findByLabelText('Setup code')
    type('Setup code', 'WRONG-CODE')
    type('New password', SAMPLE_PASSWORD)
    type('New password again', SAMPLE_PASSWORD)
    press('Set password and continue')
    const alert = await screen.findByRole('alert')
    expect(alert.textContent).toContain('run "memory-service first-run" again')
    expect(document.body.textContent).not.toContain('your agent for a new')
  })

  it('keeps the plain password page for an install whose guide is already finished', async () => {
    open('first-run')
    await screen.findByRole('heading', { name: 'Set your password' })
    expect(screen.queryByText(/Step 1 of 6/)).toBeNull()
  })
})

describe('the guide', () => {
  it('opens after the first password, on the first step that is not done, and shows every step with its state', async () => {
    await signedInGuide()
    await screen.findByTestId('address')
    expect(screen.getByTestId('step-address')).toBeTruthy()
    expect(rail()).toEqual([
      ['password', 'done'], ['database', 'done'], ['address', 'current'], ['account', 'todo'], ['models', 'todo'], ['agent', 'todo'], ['ready', 'todo'],
    ])
    // The ordinary pages are not there until the guide is finished or left.
    expect(screen.queryByRole('navigation', { name: 'Memory pages' })).toBeNull()

    go('database')
    const database = await screen.findByTestId('database')
    expect(database.textContent).toContain('Memory can reach its database')
    expect(database.textContent).toContain('All 61 updates of this version are in place.')
  })

  it('offers one action for a database that needs an update, and says what to do when it is refused', async () => {
    const { backend } = open('new-install')
    backend.state.setup.pending = 3
    backend.state.setup.updateRefused = true
    await screen.findByLabelText('Setup code')
    type('Setup code', SAMPLE_SETUP_CODE)
    type('New password', SAMPLE_PASSWORD)
    type('New password again', SAMPLE_PASSWORD)
    press('Set password and continue')
    const database = await screen.findByTestId('database')
    expect(rail()[1]).toEqual(['database', 'failed'])
    expect(database.textContent).toContain("3 of this version's 61 updates are not in place yet.")
    press('Update the database')
    const alert = await screen.findByRole('alert')
    expect(alert.textContent).toContain('is not allowed to change the database')
    expect(alert.textContent).toContain('run "memory-service first-run", then press Check again')

    backend.state.setup.updateRefused = false
    press('Update the database')
    await waitFor(() => expect(screen.getByTestId('database').textContent).toContain('The database is up to date'))
    expect(rail()[1]).toEqual(['database', 'done'])
  })

  it('does not call a database unreachable when its sign-in simply may not read the update history', async () => {
    const { backend } = open('working', '#/setup/database')
    backend.state.setup.historyHidden = true
    const database = await screen.findByTestId('database')
    expect(database.textContent).toContain('Memory can reach its database')
    expect(database.textContent).toContain('Updates are handled by whoever installs Memory here')
    expect(rail()[1]).toEqual(['database', 'done'])
    expect(screen.queryByRole('alert')).toBeNull()
  })

  it('keeps a link inside the Accounts or Models page on that step of the guide', async () => {
    await signedInGuide()
    window.location.hash = '#/models/writer'
    fireEvent(window, new HashChangeEvent('hashchange'))
    expect(await screen.findByTestId('step-models')).toBeTruthy()
    window.location.hash = '#/accounts/openrouter'
    fireEvent(window, new HashChangeEvent('hashchange'))
    expect(await screen.findByTestId('step-account')).toBeTruthy()
  })

  it('resumes where it stopped: a new page load opens the first unfinished step', async () => {
    const first = await signedInGuide()
    await screen.findByTestId('address')
    press('Use this computer only')
    await waitFor(() => expect(rail()[2]).toEqual(['address', 'done']))
    first.unmount()

    // The same install later, in a new browser tab.
    window.location.hash = ''
    render(<App api={createClient(first.backend.transport)} pollMs={15} now={() => NOW} />)
    expect(await screen.findByTestId('step-account')).toBeTruthy()
    expect(rail().slice(0, 4)).toEqual([['password', 'done'], ['database', 'done'], ['address', 'done'], ['account', 'current']])
  })

  it('takes a secure address, refuses a plain one, and waits until the owner signs in through it', async () => {
    const { backend } = await signedInGuide()
    const address = await screen.findByTestId('address')
    fireEvent.click(within(address).getByRole('radio', { name: 'I have a secure address' }))
    press('Save this address')
    expect(screen.getByRole('alert').textContent).toContain('Enter the secure address first')
    type('Address of this site', 'http://memory.example.com')
    press('Save this address')
    await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('That is not a secure address.'))
    type('Address of this site', 'https://memory.example.com')
    type(/Address for coding agents/, 'https://agents.example.com')
    press('Save this address')
    const status = await screen.findByTestId('address-status')
    expect(status.textContent).toContain('Now open the new address and sign in there')
    expect(within(status).getByRole('link', { name: 'Open https://memory.example.com' }).getAttribute('href')).toBe('https://memory.example.com/#/setup/address')
    expect(rail()[2]).toEqual(['address', 'waiting'])

    // The owner signs in there; this page notices by itself.
    backend.state.setup.address!.verified = true
    await waitFor(() => expect(screen.getByTestId('address-status').textContent).toContain('Your address works'))
    expect(rail()[2]).toEqual(['address', 'done'])
  })

  it('installs a certificate, explaining each thing that can be wrong with it', async () => {
    const { backend } = await signedInGuide()
    backend.state.setup.busyPorts = [9000]
    const address = await screen.findByTestId('address')
    fireEvent.click(within(address).getByRole('radio', { name: 'Install my certificate' }))
    const install = () => press(/Install the certificate|Replace the certificate/)
    const refused = async (words: string) => waitFor(() => expect(screen.getByRole('alert').textContent).toContain(words))

    install()
    await refused('Enter the name the certificate is for')
    type('Name the certificate is for', 'other.example.com')
    install()
    await refused('Paste both the certificate and its private key.')
    type('Certificate', 'not a certificate')
    type('Private key', SAMPLE_CERTIFICATE_KEY)
    install()
    await refused('Memory could not read that certificate.')
    type('Certificate', SAMPLE_CERTIFICATE)
    type('Private key', 'not a key')
    install()
    await refused('Memory could not read that key.')
    type('Private key', SAMPLE_CERTIFICATE_KEY)
    type('Certificate', SAMPLE_CERTIFICATE.replace('c2FtcGxl', 'EXPIRED'))
    install()
    await refused('That certificate has already run out.')
    type('Certificate', SAMPLE_CERTIFICATE)
    install()
    await refused('That certificate is for a different name.')
    type('Name the certificate is for', SAMPLE_HOST)
    type('Port for coding agents', '9000')
    install()
    await refused('Memory could not open that port on this computer')
    type('Port for coding agents', '8444')
    install()

    const status = await screen.findByTestId('address-status')
    expect(status.textContent).toContain('Now open the new address and sign in there')
    expect(status.textContent).toContain(`https://${SAMPLE_HOST}:8443`)
    expect(within(status).getByTestId('certificate').textContent).toContain('Runs out 10 Jan 2027 (90 days)')
    // The pair was sent once and is gone from the page; the request log holds no secret.
    expect((screen.getByLabelText('Private key') as HTMLTextAreaElement).value).toBe('')
    expect(JSON.stringify(backend.requests)).not.toContain('PRIVATE KEY')

    // A certificate close to its end is called out, with what to do.
    type('Certificate', SAMPLE_CERTIFICATE.replace('c2FtcGxl', 'SOON'))
    type('Private key', SAMPLE_CERTIFICATE_KEY)
    install()
    await waitFor(() => expect(screen.getByTestId('certificate').textContent).toContain('It runs out soon.'))
  })

  it('shows the accounts a build for other people offers: API keys and Codex, never the Claude subscription', async () => {
    await signedInGuide()
    go('account')
    await screen.findByTestId('step-account')
    await screen.findByTestId('account-openrouter')
    const offered = [...document.querySelectorAll('[data-testid^="account-"]')].map(card => card.getAttribute('data-testid'))
    expect(offered.sort()).toEqual(['account-anthropic', 'account-codex-subscription', 'account-gemini', 'account-grok', 'account-openai', 'account-openrouter'])
    expect(screen.queryByTestId('account-claude-subscription')).toBeNull()
    expect(screen.queryByRole('heading', { name: /Claude subscription/ })).toBeNull()
  })

  it('walks account, models and background work to done on the site\'s own pages', async () => {
    const { backend } = await signedInGuide()
    go('account')
    expect((await screen.findByRole('status')).textContent).toContain('Connect an account.')
    const account = await screen.findByTestId('account-openrouter')
    fireEvent.click(within(account).getByRole('button', { name: 'Connect' }))
    fireEvent.change(within(account).getByLabelText(/key/i), { target: { value: 'sk-or-example' } })
    fireEvent.click(within(account).getByRole('button', { name: /Connect/ }))
    await waitFor(() => expect(rail()[3]).toEqual(['account', 'done']))
    expect(screen.getByTestId('continue').textContent).toContain('Continue')

    next()
    await screen.findByTestId('step-models')
    expect(screen.getAllByRole('status')[0].textContent).toContain('Still to do: Search, Ranking, Writer and Judge.')
    // Every role gets a tested model, as the Models page does it.
    for (const [role, model] of [['search', 'voyageai/voyage-4-large'], ['ranking', 'voyageai/rerank-3'], ['writer', 'google/gemini-2.5-flash'], ['judge', 'google/gemini-2.5-flash']] as const) {
      backend.state.roles[role] = { revision: 3, applied: choiceOf(model), lastSuccess: new Date(NOW).toISOString(), following: 1 }
    }
    await waitFor(() => expect(screen.getAllByRole('status')[0].textContent).toContain('turn background work on'))
    expect(rail()[4]).toEqual(['models', 'current'])
    fireEvent.click(within(await screen.findByTestId('background-work')).getByRole('button', { name: 'Turn on for every project' }))
    await waitFor(() => expect(rail()[4]).toEqual(['models', 'done']))
  })

  it('offers background work when the overview answers slower than the guide polls (EX-250)', async () => {
    const { backend, slow } = await signedInGuide()
    backend.state.accounts.openrouter = { ...backend.state.accounts.openrouter, connected: true, verified: true }
    go('models')
    await screen.findByTestId('step-models')
    // Each answer now takes several poll intervals. A reload must not throw
    // the answer in flight away, or the guide never sees the applied roles.
    slow.overviewMs = 120
    for (const [role, model] of [['search', 'voyageai/voyage-4-large'], ['ranking', 'voyageai/rerank-3'], ['writer', 'google/gemini-2.5-flash'], ['judge', 'google/gemini-2.5-flash']] as const) {
      backend.state.roles[role] = { revision: 3, applied: choiceOf(model), lastSuccess: new Date(NOW).toISOString(), following: 1 }
    }
    await waitFor(() => expect(screen.getAllByRole('status')[0].textContent).toContain('turn background work on'), { timeout: 2000 })
    fireEvent.click(within(await screen.findByTestId('background-work')).getByRole('button', { name: 'Turn on for every project' }))
    await waitFor(() => expect(rail()[4]).toEqual(['models', 'done']), { timeout: 2000 })
  })

  it('connects the first coding agent with a copyable step and shows when it has run', async () => {
    const { backend } = await signedInGuide()
    go('agent')
    const agent = await screen.findByTestId('agent')
    expect(agent.textContent).toContain('You get one command to copy.')
    press('Create the step')
    const command = await screen.findByTestId('command')
    expect(command.textContent).toBe(`curl -fsS http://127.0.0.1:8190/api/memory/v1/host/install.py | python3 - --url http://127.0.0.1:8190 --code ${SAMPLE_INSTALL_CODE}`)
    expect(within(screen.getByTestId('agent')).getByRole('button', { name: 'Copy the command' })).toBeTruthy()
    expect(screen.getByTestId('agent').textContent).toContain('Waiting for the command to run.')
    expect(rail()[5]).toEqual(['agent', 'waiting'])

    // The installer could not set one agent up: said plainly, with the one thing to do.
    backend.state.setup.install!.used = true
    backend.state.setup.install!.report = { healthy: false, agents: ['codex'], failed: ['claude'] }
    await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('Claude Code could not be set up on that computer. Create a new step below and run it again'))
    expect(rail()[5]).toEqual(['agent', 'failed'])

    // Run again: the page turns done by itself and names what is connected.
    press('Create a new step')
    await screen.findByTestId('command')
    backend.state.setup.install!.used = true
    backend.state.setup.install!.report = { healthy: true, agents: ['claude', 'codex', 'instructions'], failed: [] }
    await waitFor(() => expect(rail()[5]).toEqual(['agent', 'done']))
    expect(screen.getByText(/Connected and checked: Claude Code and Codex\./)).toBeTruthy()

    expect(screen.queryByTestId('command')).toBeNull()
  })

  it('offers the secure address for an agent on another computer only when one exists', async () => {
    const { backend } = await signedInGuide()
    go('agent')
    await screen.findByTestId('agent')
    expect(screen.queryByRole('radio', { name: 'Another computer' })).toBeNull()
    backend.state.setup.address = { mode: 'address', site_origin: 'https://memory.example.com', agent_origin: 'https://agents.example.com', verified: true }
    go('database'); go('agent')
    fireEvent.click(await screen.findByRole('radio', { name: 'Another computer' }))
    press('Create the step')
    expect((await screen.findByTestId('command')).textContent).toContain('--url https://agents.example.com --code ')
  })

  it('never dead-ends: the last step lists what is open, and Open Memory closes the guide for good', async () => {
    const { backend } = await signedInGuide()
    expect(screen.getByTestId('continue').textContent).toContain('Skip for now')
    go('ready')
    const summary = await screen.findByTestId('summary')
    expect(screen.getByRole('heading', { name: 'Almost there' })).toBeTruthy()
    expect(within(summary).getByTestId('summary-database').textContent).toContain('Done')
    expect(within(within(summary).getByTestId('summary-agent')).getByRole('link', { name: 'Finish this step' }).getAttribute('href')).toBe('#/setup/agent')
    fireEvent.click(screen.getByTestId('finish'))
    await screen.findByRole('navigation', { name: 'Memory pages' })
    expect(backend.state.setup.finished).toBe(true)
    expect(window.location.hash).toBe('#/models')

    // It stays in the menu, and opens again on what is still open.
    fireEvent.click(screen.getByRole('link', { name: 'Setup guide' }))
    go('ready')
    expect((await screen.findByTestId('finish')).textContent).toContain('Back to Memory')
  })

  it('does not appear for an install that was set up before the guide existed', async () => {
    open('working')
    await screen.findByRole('navigation', { name: 'Memory pages' })
    expect(screen.queryByRole('navigation', { name: 'Setup steps' })).toBeNull()
  })
})

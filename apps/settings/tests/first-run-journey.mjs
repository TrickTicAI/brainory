#!/usr/bin/env node
// A new owner's first hour in a real browser, on a clean install (EX-39):
// an empty disposable database that only `memory-service first-run` has
// touched, with provider calls answered locally. From the setup code to a
// coding agent that remembers, through the first-run guide and nothing else:
// no agent and no hand-edited file.
//
//   node tests/first-run-journey.mjs --state FILE --certificate FILE --key FILE --tls-ports SITE,AGENTS
//        --agent-home DIR --agent-path DIR [--screenshots DIR]
//
// FILE is what `memory-fixture-settings --fresh` wrote. The certificate is a
// throwaway one for `localhost` the runner made, the ports are free loopback
// ports for it, and the agent home is an empty home folder standing in for the
// computer a coding agent runs on. `scripts/dev/settings_journey.py --first-run`
// starts everything and runs this.
import { begin as junitBegin, result as junitResult } from './junit.mjs'
import { execFile } from 'node:child_process'
import { promisify } from 'node:util'

const execute = promisify(execFile)
import { existsSync, mkdirSync, readFileSync, readdirSync, statSync } from 'node:fs'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { chromium } from 'playwright-core'
import { savePageText } from './page-text.mjs'

const HERE = fileURLToPath(new URL('.', import.meta.url))
const args = process.argv.slice(2)
const option = name => { const at = args.indexOf(name); return at >= 0 ? args[at + 1] : undefined }
const screenshots = option('--screenshots') && resolve(option('--screenshots'))
const SECURITY_HEADERS = JSON.parse(readFileSync(join(HERE, '..', 'security-headers.json'), 'utf8'))

const PASSWORD = 'a long enough password'
const KEY = 'sk-or-journey-0123456789abcdef'
const STEPS = ['password', 'database', 'address', 'account', 'models', 'agent', 'ready']

function fail(message) { throw new Error(message) }

/** An installed Chromium: named explicitly, on PATH, or the newest one Playwright already downloaded. Nothing is installed here. */
function findChromium() {
  const explicit = process.env.SETTINGS_CHROMIUM
  if (explicit) return existsSync(explicit) ? explicit : fail(`SETTINGS_CHROMIUM does not exist: ${explicit}`)
  for (const directory of (process.env.PATH ?? '').split(':')) {
    for (const name of ['chromium', 'chromium-browser', 'google-chrome', 'google-chrome-stable']) {
      if (directory && existsSync(join(directory, name))) return join(directory, name)
    }
  }
  const cache = process.env.PLAYWRIGHT_BROWSERS_PATH || join(homedir(), '.cache', 'ms-playwright')
  const builds = existsSync(cache) ? readdirSync(cache).filter(name => /^chromium-\d+$/.test(name))
    .sort((left, right) => Number(right.split('-')[1]) - Number(left.split('-')[1])) : []
  for (const build of builds) {
    for (const folder of ['chrome-linux64', 'chrome-linux']) {
      const candidate = join(cache, build, folder, 'chrome')
      if (existsSync(candidate)) return candidate
    }
  }
  return fail('No Chromium found. Set SETTINGS_CHROMIUM to a Chromium or Chrome executable; this test does not install one.')
}

const steps = []
async function step(name, run) {
  const started = Date.now()
  junitBegin(name)
  try { await run() } catch (error) { error.message = `${name}: ${error.message}`; junitResult('apps/settings/tests/first-run-journey.mjs', name, started, error); throw error }
  junitResult('apps/settings/tests/first-run-journey.mjs', name, started)
  steps.push(name)
  console.log(`  ok  ${name} (${Date.now() - started} ms)`)
}

async function main() {
  const need = name => option(name) ?? fail('usage: node tests/first-run-journey.mjs --state FILE --certificate FILE --key FILE --tls-ports SITE,AGENTS --agent-home DIR --agent-path DIR [--screenshots DIR]')
  const service = JSON.parse(readFileSync(need('--state'), 'utf8'))
  const certificate = readFileSync(need('--certificate'), 'utf8')
  const privateKey = readFileSync(need('--key'), 'utf8')
  const [sitePort, agentPort] = need('--tls-ports').split(',').map(Number)
  const agentHome = resolve(need('--agent-home'))
  const agentPath = resolve(need('--agent-path'))
  if (service.host_token || !service.setup_code) fail('this journey needs a clean install: start the fixture with --fresh')
  const base = service.site
  const secureBase = `https://localhost:${sitePort}`
  const browser = await chromium.launch({ executablePath: findChromium(), args: ['--no-sandbox', '--disable-dev-shm-usage'] })
  const problems = []

  /** Every answer must come from the site itself, with its headers, and never be a server failure. */
  function watch(page, origin) {
    page.on('pageerror', error => problems.push(`page error: ${error.message}`))
    page.on('console', message => { if (message.type() === 'error' && !message.text().startsWith('Failed to load resource')) problems.push(`console error: ${message.text()}`) })
    page.on('request', request => {
      const url = request.url()
      if (!url.startsWith(origin) && !url.startsWith('data:') && !url.startsWith('blob:')) problems.push(`request left the site: ${url}`)
    })
    page.on('response', response => {
      if (response.status() >= 500) problems.push(`the service failed: ${response.status()} ${response.url()}`)
      const path = new URL(response.url()).pathname
      for (const [name, value] of Object.entries(SECURITY_HEADERS)) {
        if (response.headers()[name] !== value) problems.push(`${path} came without the site's ${name}`)
      }
      if (path.startsWith('/api/') && response.headers()['cache-control'] !== 'no-store') problems.push(`${path} may be stored by the browser`)
    })
    return page
  }
  const see = (scope, text, options = {}) => scope.getByText(text, options).first().waitFor({ state: 'visible', timeout: 30_000 })
  const card = (page, id) => page.getByTestId(id)
  const button = (scope, name) => scope.getByRole('button', { name, exact: true })
  /** The guide's steps as the rail shows them: `{database: 'done', ...}`. */
  const rail = async page => Object.fromEntries(await page.getByRole('navigation', { name: 'Setup steps' }).getByRole('link')
    .evaluateAll(links => links.map(link => [link.dataset.step, link.dataset.state])))
  const railShows = async (page, name, state) => page.locator(`[data-step="${name}"][data-state="${state}"]`).waitFor({ timeout: 30_000 })
    .catch(async error => { error.message = `step ${name} should be ${state}; the rail shows ${JSON.stringify(await rail(page))}`; throw error })
  const onStep = (page, name) => page.getByTestId(`step-${name}`).waitFor({ timeout: 30_000 })
  const next = async (page, name) => { await page.getByTestId('continue').click(); await onStep(page, name) }
  async function shoot(page, name, options = {}) {
    if (!screenshots) return
    mkdirSync(screenshots, { recursive: true })
    for (const scheme of ['light', 'dark']) {
      await page.emulateMedia({ colorScheme: scheme })
      await page.screenshot({ path: join(screenshots, `${name}-${scheme}.png`), ...options })
      await savePageText(page, join(screenshots, `${name}-${scheme}.png`))
    }
    await page.emulateMedia({ colorScheme: 'dark' })
  }
  /** Pick an account and a model for a role on the Models page inside the guide, test it and apply it. */
  async function choose(page, role, model) {
    const scope = card(page, `role-${role}`)
    // A role with a model in use opens its flow from Change.
    if (await button(scope, 'Change').count()) await button(scope, 'Change').click()
    await scope.getByLabel('Account').selectOption({ label: 'OpenRouter' })
    await scope.getByLabel('Model').selectOption({ label: model })
    await button(scope, 'Test').click()
    try { await see(scope, 'Apply turns it on for every project.') } catch (error) {
      error.message = `${role} did not pass its test for ${model}; the card says: ${(await scope.textContent()).slice(-400)} (${error.message.split('\n')[0]})`
      throw error
    }
    await button(scope, 'Apply to every project').click()
    await see(scope, /Applied\.|Every project is re-indexing/)
    await card(page, `projects-${role}`).filter({ hasText: /All [0-9,]+ projects use it\./ }).waitFor({ timeout: 60_000 })
  }
  /** The copyable step exactly as the page shows it, run on the agent's computer: an empty home, and only python3 and curl to hand. */
  async function runOnAgentComputer(command) {
    try {
      // Keep the browser event loop responsive during the multi-request install.
      const result = await execute('/bin/sh', ['-c', command], { env: { HOME: agentHome, PATH: agentPath }, encoding: 'utf8', timeout: 300_000 })
      return { status: 0, said: result.stdout }
    } catch (error) {
      return { status: error.code ?? 1, said: `${error.stdout ?? ''}${error.stderr ?? ''}`, failure: { code: error.code, signal: error.signal, killed: error.killed } }
    }
  }
  const newContext = (options = {}) => browser.newContext({ viewport: { width: 1280, height: 860 }, colorScheme: 'dark', deviceScaleFactor: 1, ...options })

  try {
    let context = await newContext()
    let page = watch(await context.newPage(), new URL(base).origin)
    await page.goto(base)

    await step('a new install opens on step 1 of the guide and explains a wrong setup code without assuming an agent', async () => {
      await page.getByRole('heading', { name: 'Set up Memory' }).waitFor()
      await see(page, 'Step 1 of 6: choose the password you will sign in with.')
      await shoot(page, 'first-run-password')
      const submit = () => page.getByRole('button', { name: 'Set password and continue' }).click()
      await page.getByLabel('Setup code').fill('AAAAA-BBBBB-CCCCC-DDDDD-EEEEE')
      await page.getByLabel('New password', { exact: true }).fill(PASSWORD)
      await page.getByLabel('New password again').fill(PASSWORD)
      await submit()
      await see(page, 'That setup code did not work.')
      await see(page, 'run "memory-service first-run" again on the computer where Memory is installed')
      if (await page.getByText('ask your agent', { exact: false }).count()) fail('a new owner is told to ask an agent')
      await page.getByLabel('Setup code').fill(service.setup_code.toLowerCase())
      await submit()
      await page.getByRole('navigation', { name: 'Setup steps' }).waitFor()
    })

    await step('the guide replaces the pages, shows every step with its state, and confirms the database', async () => {
      // The first step that is not done is the address; password and database already are.
      await onStep(page, 'address')
      const shown = await rail(page)
      if (Object.keys(shown).join() !== STEPS.join()) fail(`the rail lists ${Object.keys(shown).join(', ')}`)
      if (shown.password !== 'done' || shown.database !== 'done' || shown.address !== 'current') fail(`unexpected states: ${JSON.stringify(shown)}`)
      for (const later of ['account', 'models', 'agent', 'ready']) if (shown[later] !== 'todo') fail(`${later} should still be to do`)
      if (await page.getByRole('navigation', { name: 'Memory pages' }).count()) fail('the ordinary menu is shown before the guide is finished')
      await page.locator('[data-step="database"]').click()
      const database = card(page, 'database')
      await see(database, 'Memory can reach its database')
      await see(database, 'The database is up to date')
      await see(database, /All \d+ updates of this version are in place\./)
      await shoot(page, 'first-run-database')
      await next(page, 'address')
    })

    await step('the address step refuses a plain address and a certificate for another name, each with what to do', async () => {
      const address = card(page, 'address')
      await see(page, 'Memory answers on this computer only until you choose otherwise.')
      await address.getByRole('radio', { name: 'I have a secure address' }).click()
      await address.getByLabel('Address of this site').fill('http://memory.example.com')
      await button(address, 'Save this address').click()
      await see(address, 'That is not a secure address. Enter it as https:// followed by the name')
      await address.getByRole('radio', { name: 'Install my certificate' }).click()
      await see(address, 'Memory serves https itself with it and never issues or renews one')
      await address.getByLabel('Name the certificate is for').fill('elsewhere.example.com')
      await address.getByLabel('Certificate', { exact: true }).fill(certificate)
      await address.getByLabel('Private key').fill(privateKey)
      await address.getByLabel('Port for this site').fill(String(sitePort))
      await address.getByLabel('Port for coding agents').fill(String(agentPort))
      await button(address, 'Install the certificate').click()
      await see(address, 'That certificate is for a different name.')
      await address.getByLabel('Private key').fill('-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n')
      await address.getByLabel('Name the certificate is for').fill('localhost')
      await button(address, 'Install the certificate').click()
      await see(address, /Memory could not read that key\.|That key does not belong to that certificate\./)
      if (await card(page, 'address-status').count()) fail('a refused certificate changed the address')
    })

    await step('the owner installs their certificate: Memory serves https at once and waits for a sign-in there', async () => {
      const address = card(page, 'address')
      await address.getByLabel('Private key').fill(privateKey)
      await button(address, 'Install the certificate').click()
      const status = card(page, 'address-status')
      await see(status, 'Now open the new address and sign in there')
      await see(status, `Waiting for you to sign in at ${secureBase}.`)
      await see(card(page, 'certificate'), /Runs out \d+ \w+ \d{4} \(\d+ days\)/)
      await railShows(page, 'address', 'waiting')
      if (await address.getByLabel('Private key').inputValue()) fail('the private key stayed on the page after it was sent')
      await shoot(page, 'first-run-address', { fullPage: true })

      // Another device: a browser that reaches Memory only through the new address.
      const other = await newContext({ ignoreHTTPSErrors: true })
      const there = watch(await other.newPage(), secureBase)
      await there.goto(`${secureBase}/#/setup/address`)
      await there.getByRole('heading', { name: 'Memory', exact: true }).waitFor()
      await there.getByLabel('Password').fill(PASSWORD)
      await there.getByRole('button', { name: 'Sign in' }).click()
      await see(card(there, 'address-status'), 'You are using this address now')
      const cookies = await other.cookies(secureBase)
      if (!cookies.some(cookie => cookie.name === '__Host-tm-settings' && cookie.secure && cookie.httpOnly)) fail('the https sign-in did not get a secure cookie')
      // The agent API answers over https with the same certificate.
      const health = await other.request.get(`https://localhost:${agentPort}/health`)
      if (health.status() !== 204) fail(`the agent API did not answer over https (${health.status()})`)
      await other.close()

      // Back on the first page, the step turns done by itself.
      await see(status, 'Your address works')
      await railShows(page, 'address', 'done')
    })

    await step('closed half way, the guide opens again where it stopped', async () => {
      await context.close()
      context = await newContext()
      page = watch(await context.newPage(), new URL(base).origin)
      await page.goto(base)
      // No setup code this time: the password exists, and the guide is still open.
      await page.getByRole('heading', { name: 'Memory', exact: true }).waitFor()
      await page.getByLabel('Password').fill(PASSWORD)
      await page.getByRole('button', { name: 'Sign in' }).click()
      await onStep(page, 'account')
      const shown = await rail(page)
      for (const done of ['password', 'database', 'address']) if (shown[done] !== 'done') fail(`${done} was lost: ${JSON.stringify(shown)}`)
      if (shown.account !== 'current') fail(`the guide did not resume on the account step: ${JSON.stringify(shown)}`)
    })

    await step('a build for other people offers API keys and Codex, never the Claude subscription', async () => {
      await card(page, 'account-openrouter').waitFor()
      const offered = (await page.locator('[data-testid^="account-"]').evaluateAll(cards => cards.map(item => item.dataset.testid))).sort()
      const expected = ['account-anthropic', 'account-codex-subscription', 'account-gemini', 'account-grok', 'account-openai', 'account-openrouter']
      if (offered.join() !== expected.join()) fail(`the install offers ${offered.join(', ')}`)
      if (await page.getByRole('heading', { name: /Claude subscription/ }).count()) fail('Claude subscription is offered')
      await see(card(page, 'account-codex-subscription'), 'Sign in')
    })

    await step('one account is connected on the site\'s own Accounts page, inside the guide', async () => {
      await see(page, 'Connect an account.')
      const openrouter = card(page, 'account-openrouter')
      // A tile until it is connected: Connect opens its key box.
      await button(openrouter, 'Connect').click()
      await openrouter.getByLabel('OpenRouter key').fill(KEY)
      await button(openrouter, 'Connect').click()
      await see(openrouter, 'Saved.')
      await railShows(page, 'account', 'done')
      await shoot(page, 'first-run-account')
      if (!(await page.getByTestId('continue').textContent()).includes('Continue')) fail('a finished step should offer Continue')
      await next(page, 'models')
    })

    await step('a model whose test fails is explained and changes nothing; then every role gets a tested model', async () => {
      await see(page, 'Still to do: Search, Ranking, Writer and Judge.')
      const writer = card(page, 'role-writer')
      await writer.getByLabel('Account').selectOption({ label: 'OpenRouter' })
      await writer.getByLabel('Model').selectOption({ label: 'Fixture model that fails its test' })
      await button(writer, 'Test').click()
      await see(writer, 'The test failed, so Apply stays off.')
      if (await button(writer, 'Apply to every project').isEnabled()) fail('Apply is on after a failed test')
      await choose(page, 'writer', 'Fixture Writer Small')
      await choose(page, 'judge', 'Fixture Judge Large')
      await choose(page, 'ranking', 'voyageai/rerank-3')
      await choose(page, 'search', 'Voyage 4 Large')
      // Every role has a model; what is left is said in one sentence with its one button.
      await see(page, 'turn background work on')
      const work = card(page, 'background-work')
      await button(work, 'Turn on for every project').click()
      await railShows(page, 'models', 'done')
      await shoot(page, 'first-run-models')
      await next(page, 'agent')
    })

    let installed
    await step('the first coding agent: a wrong code is refused in plain words, the copied step connects it, and the page shows it', async () => {
      const agent = card(page, 'agent')
      await see(agent, 'You get one command to copy.')
      // The agent is on this computer or another one, now that a secure address exists.
      await agent.getByRole('radio', { name: 'This computer' }).waitFor()
      await button(agent, 'Create the step').click()
      const command = (await agent.getByTestId('command').textContent()).trim()
      const expected = new RegExp(`^curl -fsS ${service.api}/api/memory/v1/host/install\\.py \\| python3 - --url ${service.api} --code [A-Z2-9]{5}(-[A-Z2-9]{5}){4}$`)
      if (!expected.test(command)) fail(`unexpected install step: ${command}`)
      await button(agent, 'Copy the command').waitFor()
      await see(agent, 'Waiting for the command to run.')
      await railShows(page, 'agent', 'waiting')
      await shoot(page, 'first-run-agent')

      const wrong = await runOnAgentComputer(command.replace(/--code \S+$/, '--code AAAAA-BBBBB-CCCCC-DDDDD-EEEEE'))
      if (wrong.status === 0 || !wrong.said.includes('The code was not accepted.')) fail(`a wrong code was not refused plainly: ${wrong.said}`)
      if (existsSync(join(agentHome, '.config/tricktic-memory/host-client.json'))) fail('a refused code installed something')

      const run = await runOnAgentComputer(command)
      if (run.status !== 0) fail(`the install step failed: ${run.said}; process: ${JSON.stringify(run.failure)}`)
      if (!run.said.includes('Memory is connected for: Claude Code')) fail(`the installer did not say what it connected: ${run.said}`)
      if (run.said.includes('memhost_') || run.said.includes('{')) fail('the installer printed more than plain sentences')
      // Nobody presses anything: the page notices the report.
      await see(page, /Connected and checked: .*Claude Code/)
      await railShows(page, 'agent', 'done')

      const config = join(agentHome, '.config/tricktic-memory/host-client.json')
      if ((statSync(config).mode & 0o777) !== 0o600) fail('the host credential is readable by others')
      installed = JSON.parse(readFileSync(config, 'utf8'))
      if (installed.url !== service.api || !installed.token.startsWith('memhost_')) fail('the installed client points somewhere else')
      if (!JSON.parse(readFileSync(join(agentHome, '.claude/settings.json'), 'utf8')).hooks) fail('Claude Code was not given its memory hooks')
      // The same code a second time: spent.
      const again = await runOnAgentComputer(command)
      if (again.status === 0 || !again.said.includes('The code was not accepted.')) fail('an install code worked twice')
    })

    await step('the connected agent saves a memory in a repository nobody set up', async () => {
      const response = await fetch(`${service.api}/api/memory/v1/host/write`, {
        method: 'POST',
        headers: {
          authorization: `Bearer ${installed.token}`, 'content-type': 'application/json', 'x-memory-scope': 'project:first-repository',
          'x-memory-contract': 'ade.memory.facade.v1', 'idempotency-key': 'first-run-journey-save',
        },
        body: JSON.stringify({ tool: 'remember', agent: 'claude', arguments: { content: 'The owner set this install up through the guide.', kind: 'semantic' } }),
      })
      if (response.status !== 200) fail(`the agent API refused the first save (${response.status}: ${await response.text()})`)
    })

    await step('the last step sums up, opens Memory, and the guide stays in the menu without coming back by itself', async () => {
      await next(page, 'ready')
      await page.getByRole('heading', { name: 'Memory is ready' }).waitFor()
      const summary = card(page, 'summary')
      for (const name of STEPS.slice(0, -1)) await see(summary.getByTestId(`summary-${name}`), 'Done')
      if (await summary.getByRole('link', { name: 'Finish this step' }).count()) fail('a finished guide lists an open step')
      await shoot(page, 'first-run-ready')
      await page.getByTestId('finish').click()
      await page.getByRole('navigation', { name: 'Memory pages' }).waitFor()
      await see(page, "Memory's models are working")
      await page.reload()
      await page.getByRole('navigation', { name: 'Memory pages' }).waitFor()
      if (await page.getByRole('navigation', { name: 'Setup steps' }).count()) fail('the guide came back after it was finished')
      await page.getByRole('link', { name: 'Setup guide', exact: true }).click()
      await page.getByRole('navigation', { name: 'Setup steps' }).waitFor()
      await page.getByTestId('finish').waitFor()
      await see(page, 'Back to Memory')
    })

    await step('every step of the guide fits a phone with no sideways scrolling', async () => {
      await page.setViewportSize({ width: 390, height: 844 })
      for (const name of STEPS) {
        await page.goto(`${base}#/setup/${name}`)
        await onStep(page, name)
        await page.getByTestId(name === 'ready' ? 'finish' : 'continue').waitFor()
        const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth)
        if (overflow > 1) fail(`the ${name} step is ${overflow}px wider than the phone`)
        if (name === 'address') await shoot(page, 'first-run-phone-address', { fullPage: true })
      }
    })

    if (problems.length) fail(`the site misbehaved:\n  ${[...new Set(problems)].join('\n  ')}`)
    console.log(`First-run journey passed: ${steps.length} steps on a clean install.`)
  } finally {
    await browser.close()
  }
}

main().catch(error => { console.error(`First-run journey FAILED\n${error.stack ?? error.message}`); process.exit(1) })

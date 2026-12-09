#!/usr/bin/env node
// The owner's whole journey in a real browser against a real memory service:
// the settings site, its sign-in and its account API on a disposable database,
// with provider calls answered by the service fixture instead of sent.
//
//   node tests/journey.mjs --state FILE --providers DIR --vendor-log FILE [--screenshots DIR]
//
// FILE is what `memory-fixture-settings` wrote when it started: the site's
// address, the agent API's address, the one-time setup code and a host
// credential. DIR is the folder that steers the stand-in Codex and Claude
// executables, and the vendor log is what the stand-in OpenAI, Gemini, Grok
// and Anthropic servers were asked (scripts/tests/fixtures/settings_fake_providers.py).
// `scripts/dev/settings_journey.py` starts all of them and runs this;
// `npm run journey` does that inside a scratch database.
import { begin as junitBegin, result as junitResult } from './junit.mjs'
import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs'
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
const REFUSED_KEY = 'bad-key-0123456789abcdef'
const ROLES = ['search', 'ranking', 'writer', 'judge']
/** The four vendor keys: the account's ID, its name on the page, and the models its stand-in server lists for the key
 * that can write. Those are exactly what the page must offer: the service was given no model list and no price. */
const VENDORS = [
  // Its list also has an embedding model, which is another kind of service.
  { id: 'openai', name: 'OpenAI', models: ['gpt-4.1-mini', 'gpt-5.6-luna'] },
  // Its list also has a model that cannot generate text.
  { id: 'gemini', name: 'Gemini', models: ['Gemini 3.8 Flash'] },
  // The second is a model nothing in the service names: it is offered because the key lists it.
  { id: 'grok', name: 'Grok', models: ['grok-4.3', 'grok-9-released-today'] },
  { id: 'anthropic', name: 'Anthropic', models: ['Claude Haiku 5.5', 'Claude Opus 5.5', 'Claude Sonnet 5.5'] },
]
const vendorKey = (vendor, turn = 1) => `journey-${vendor.id}-key-${turn}-0123456789`
const CODEX_LINK = 'https://auth.openai.com/codex/device'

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
  try { await run() } catch (error) { error.message = `${name}: ${error.message}`; junitResult('apps/settings/tests/journey.mjs', name, started, error); throw error }
  junitResult('apps/settings/tests/journey.mjs', name, started)
  steps.push(name)
  console.log(`  ok  ${name} (${Date.now() - started} ms)`)
}

async function main() {
  const usage = () => fail('usage: node tests/journey.mjs --state FILE --providers DIR --vendor-log FILE [--screenshots DIR]')
  const statePath = option('--state') ?? usage()
  const control = option('--providers') ?? usage()
  const vendorLog = option('--vendor-log') ?? usage()
  const service = JSON.parse(readFileSync(statePath, 'utf8'))
  /** What the stand-ins were asked, one line each. */
  const asked = path => existsSync(path) ? readFileSync(path, 'utf8').split('\n').filter(Boolean) : []
  const base = service.site
  const origin = new URL(base).origin
  const browser = await chromium.launch({ executablePath: findChromium(), args: ['--no-sandbox', '--disable-dev-shm-usage'] })
  const problems = []

  /** An agent session's request to the agent API with the host credential: a save in `project`. */
  async function agentSaves(project, key, content) {
    const response = await fetch(`${service.api}/api/memory/v1/host/write`, {
      method: 'POST',
      headers: {
        authorization: `Bearer ${service.host_token}`, 'content-type': 'application/json', 'x-memory-scope': `project:${project}`,
        'x-memory-contract': 'ade.memory.facade.v1', 'idempotency-key': key,
      },
      body: JSON.stringify({ tool: 'remember', agent: 'claude', arguments: { content, kind: 'semantic' } }),
    })
    if (response.status !== 200) fail(`the agent API refused a save in ${project} (${response.status})`)
  }

  function watch(page) {
    page.on('pageerror', error => problems.push(`page error: ${error.message}`))
    // A refusal the journey asks for (a wrong password, a refused code) is logged by the browser; anything else is a problem.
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
  const go = async (page, name, heading = name) => {
    await page.getByRole('link', { name, exact: true }).click()
    await page.getByRole('heading', { name: heading, level: 2 }).waitFor()
  }
  /** Both themes of the page as it is now, when screenshots were asked for. */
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
  /** A role's card with its choose-test-apply flow open (it waits behind Change once a model is in use). */
  async function openRole(page, role) {
    const scope = card(page, `role-${role}`)
    await scope.waitFor()
    const change = button(scope, 'Change')
    if (await change.count()) await change.click()
    await scope.getByLabel('Account').waitFor()
    return scope
  }
  /** An account tile shows its key box once Connect is pressed. */
  async function keyBox(scope, name) {
    const box = scope.getByLabel(`${name} key`)
    if (!(await box.count())) await button(scope, 'Connect').click()
    return box
  }
  /** Pick an account and a model for a role, test it and apply it to every project. */
  async function choose(page, role, model, { confirm = false, account = 'OpenRouter' } = {}) {
    const scope = await openRole(page, role)
    await scope.getByLabel('Account').selectOption({ label: account })
    await scope.getByLabel('Model').selectOption({ label: model })
    await see(scope, 'Not tested yet.')
    if (await button(scope, 'Apply to every project').isEnabled()) fail(`${role}: Apply is on before a test`)
    await button(scope, 'Test').click()
    try { await see(scope, 'Apply turns it on for every project.') } catch (error) {
      // Say what the card showed instead, so a failure on another machine can be read.
      error.message = `${role} did not pass its test for ${model}; the card says: ${(await scope.textContent()).slice(-400)} (${error.message.split('\n')[0]})`
      throw error
    }
    await button(scope, 'Apply to every project').click()
    if (confirm) await button(card(page, 'confirm'), 'Apply and re-index').click()
    await see(scope, 'Applied.')
    // Apply starts asynchronous propagation. A later draft must not race that
    // earlier operation and be overwritten while the defaults are catching up.
    await card(page, `projects-${role}`).filter({ hasText: /All [0-9,]+ projects use it\./ }).waitFor({ timeout: 60_000 })
    return scope
  }
  const everyProjectUses = (page, role, projects) => card(page, `projects-${role}`).filter({ hasText: `All ${projects} projects use it.` }).waitFor({ timeout: 60_000 })
  /** The models a role's card offers for one account, as the page names them. */
  async function offered(page, role, account) {
    const scope = await openRole(page, role)
    await scope.getByLabel('Account').selectOption({ label: account })
    const names = await scope.getByLabel('Model').locator('option').allTextContents()
    return names.filter(name => name !== 'Choose a model')
  }
  const sameList = (found, expected, what) => { if (found.join() !== expected.join()) fail(`${what}: expected ${expected.join(', ')}; found ${found.join(', ')}`) }
  /** Open the Codex sign-in from a card and wait for its link and code. */
  async function startSignIn(page, scope, name) {
    await button(scope, name).click()
    const dialog = card(page, 'device-login')
    await dialog.getByTestId('device-code').waitFor({ timeout: 30_000 })
    const link = await dialog.getByTestId('device-link').getAttribute('href')
    if (link !== CODEX_LINK) fail(`the sign-in shows another link: ${link}`)
    const code = await dialog.getByTestId('device-code').textContent()
    if (!/^JRNY-\d{5}$/.test(code)) fail(`the sign-in shows an unexpected code: ${code}`)
    return { dialog, code }
  }
  /** The owner approves the waiting sign-in in their own browser: nothing on the page is pressed. */
  const approveSignIn = () => writeFileSync(join(control, 'approve'), '')

  try {
    const context = await browser.newContext({ viewport: { width: 1280, height: 860 }, colorScheme: 'dark', deviceScaleFactor: 1 })
    const page = watch(await context.newPage())
    await page.goto(base)

    await step('first visit asks for the setup code and a new password', async () => {
      await page.getByRole('heading', { name: 'Set your password' }).waitFor()
      await shoot(page, 'setup')
      const submit = () => page.getByRole('button', { name: 'Set password and open settings' }).click()
      await page.getByLabel('Setup code').fill('AAAAA-BBBBB-CCCCC-DDDDD-EEEEE')
      await page.getByLabel('New password', { exact: true }).fill(PASSWORD)
      await page.getByLabel('New password again').fill(PASSWORD)
      await submit()
      await see(page, 'That setup code did not work.')
      await page.getByLabel('Setup code').fill(service.setup_code.toLowerCase())
      await page.getByLabel('New password again').fill('something else entirely')
      await submit()
      await see(page, 'The two passwords are not the same.')
      await page.getByLabel('New password again').fill(PASSWORD)
      await submit()
    })

    await step('with nothing connected, Models starts with a three-step checklist', async () => {
      // The site opens on Home (a new install has no memory yet); the model settings are one click away.
      await page.waitForURL(/#\/memory\/overview/)
      await go(page, 'Models')
      await see(page, 'Memory has no models yet')
      const list = card(page, 'checklist')
      if (await list.locator('[data-step="current"]').count() !== 1) fail('exactly one step should be current')
      await see(list.locator('[data-step="current"]'), 'Connect an account')
      await shoot(page, 'overview-first-visit')
      await list.getByRole('link', { name: 'Connect an account' }).click()
      await page.getByRole('heading', { name: 'Accounts', level: 2 }).waitFor()
    })

    await step('an OpenRouter key connects and is never shown again', async () => {
      const openrouter = card(page, 'account-openrouter')
      await see(openrouter, 'Not connected')
      await (await keyBox(openrouter, 'OpenRouter')).fill(KEY)
      await button(openrouter, 'Connect').click()
      await see(openrouter, 'Saved. No model uses this account yet, so the key is checked by the first model test.')
      await see(openrouter, 'Not checked yet')
      if (await openrouter.locator('input').count()) fail('the key box should be gone once the key is saved')
      if ((await page.content()).includes(KEY)) fail('the saved key is still in the page')
      await go(page, 'Models')
      await see(card(page, 'checklist').locator('[data-step="current"]'), 'Pick models')
    })

    await step('a failed test leaves everything as it was; a passing test can be applied to every project', async () => {
      await go(page, 'Models')
      const writer = card(page, 'role-writer')
      await writer.getByLabel('Account').selectOption({ label: 'OpenRouter' })
      const offered = await writer.getByLabel('Model').locator('option').allTextContents()
      if (offered.some(text => text.includes('cannot use'))) fail('a model this account is not offered is listed')
      if (offered.some(text => text.includes('not allowed'))) fail('a model is listed as not allowed before anything set the model rules')
      await writer.getByLabel('Model').selectOption({ label: 'Fixture model that fails its test' })
      await see(writer, 'Costs $0.10 per million tokens in, $0.40 out.')
      await button(writer, 'Test').click()
      await see(writer, 'Nothing in use was changed.')
      await see(writer, 'The test failed, so Apply stays off.')
      if (await button(writer, 'Apply to every project').isEnabled()) fail('Apply is on after a failed test')
      await see(card(page, 'in-use-writer'), 'Nothing yet.')
      // Nothing was applied: every project still has no Writer, and History has no model change.
      // The install started with no model rules; that first test wrote them.
      await go(page, 'History')
      await see(card(page, 'history'), 'Connected OpenRouter')
      await see(card(page, 'history'), 'Model rules now allow OpenRouter for Writer')
      if (await card(page, 'history').getByText('now uses').count()) fail('a failed test changed a model')
      await go(page, 'Models')
      await choose(page, 'writer', 'Fixture Writer Small')
      await see(card(page, 'in-use-writer'), 'Fixture Writer Small')
      await everyProjectUses(page, 'writer', 3)
      // The key passed its first live test with that model.
      await go(page, 'Accounts')
      await see(card(page, 'account-openrouter'), 'Connected', { exact: true })
      await see(card(page, 'account-openrouter'), 'Writer', { exact: true })
    })

    await step('background work is off on this install, and one button turns it on for every project', async () => {
      await go(page, 'Models')
      const work = card(page, 'background-work')
      await see(work, 'Off for every project')
      await button(work, 'Turn on for every project').click()
      await work.waitFor({ state: 'detached' })
    })

    await step('Judge and Ranking get their models the same way', async () => {
      await go(page, 'Models')
      // OpenRouter lists this Judge model without a price. It is offered, tested and applied like any other.
      const judge = await choose(page, 'judge', 'Fixture Judge Large')
      await see(judge, 'Billed by OpenRouter at its own prices. A spending limit is set on the key, at OpenRouter.')
      await choose(page, 'ranking', 'voyageai/rerank-3')
      await everyProjectUses(page, 'judge', 3)
      await everyProjectUses(page, 'ranking', 3)
    })

    await step('applying the Search model re-indexes every memory and shows the progress', async () => {
      for (const [index, fact] of ['The deploy script lives in scripts/ops.', 'The owner prefers plain English.', 'Tests use a scratch database.'].entries()) {
        await agentSaves(index === 2 ? 'journey-beta' : 'journey-alpha', `journey-fact-${index}`, fact)
      }
      const search = await openRole(page, 'search')
      await search.getByLabel('Account').selectOption({ label: 'OpenRouter' })
      await search.getByLabel('Model').selectOption({ label: 'Voyage 4 Large' })
      await see(search, 'Applying a Search model indexes every memory once.')
      await see(search, 'Costs $0.12 per million tokens.')
      await button(search, 'Test').click()
      await see(search, 'Apply turns it on for every project.')
      await button(search, 'Apply to every project').click()
      await see(search, 'Every project is re-indexing')
      // Progress shows under Search index, below the four roles.
      const progress = card(page, 'work').getByTestId('reindex-progress')
      await progress.waitFor()
      await see(progress, /of 3 memories, \d of 3 projects done/)
      await shoot(page, 'models')
      await progress.waitFor({ state: 'detached', timeout: 60_000 })
      await everyProjectUses(page, 'search', 3)
      await go(page, 'History')
      await see(card(page, 'history'), 'Started re-indexing every memory for voyageai/voyage-4-large')
    })

    await step('a project created afterwards gets every model without anyone setting it up', async () => {
      await agentSaves('journey-gamma', 'journey-new-project', 'A repository first used after the models were chosen.')
      await go(page, 'Models')
      for (const role of ROLES) await everyProjectUses(page, role, 4)
    })

    await step('a replacement key that the provider refuses changes nothing', async () => {
      await go(page, 'Accounts')
      const openrouter = card(page, 'account-openrouter')
      await button(openrouter, 'Replace').click()
      await openrouter.getByLabel('OpenRouter key').fill(REFUSED_KEY)
      await button(openrouter, 'Test and save').click()
      await see(openrouter, 'The new key failed its live test. The key in use is unchanged.')
      await button(openrouter, 'Cancel').click()
      await button(openrouter, 'Test').click()
      await see(openrouter, 'The stored key works.')
      await see(openrouter, 'Search, Ranking, Writer and Judge', { exact: true })
      await shoot(page, 'accounts')
    })

    await step('an account limit is visible and clears after recovery', async () => {
      const toggle = paused => page.evaluate(async ({ paused, token }) => {
        const response = await fetch('/_fixture/background-pause', { method: 'POST', headers: { 'content-type': 'application/json', 'x-fixture-token': token }, body: JSON.stringify(paused) })
        if (!response.ok) throw new Error('fixture pause failed')
      }, { paused, token: service.host_token })
      await toggle(true)
      await go(page, 'History')
      await go(page, 'Accounts')
      await see(card(page, 'account-openrouter'), 'Background memory work is paused')
      await see(card(page, 'account-openrouter'), 'Limited until')
      await see(card(page, 'account-openrouter'), 'tasks are waiting')
      await toggle(false)
      await go(page, 'History')
      await go(page, 'Accounts')
      await card(page, 'account-openrouter').getByRole('status').waitFor({ state: 'hidden' })
    })

    await step('Models shows each role with its model, account and state', async () => {
      await go(page, 'History')
      await go(page, 'Models')
      await see(page, "Memory's models are working")
      const working = page.getByRole('main').getByText('Working', { exact: true })
      await working.nth(3).waitFor()
      if (await working.count() !== 4) fail('all four roles should be working')
      for (const [role, model] of [['search', 'Voyage 4 Large'], ['writer', 'Fixture Writer Small'], ['judge', 'Fixture Judge Large']]) {
        await see(card(page, `role-${role}`), model, { exact: true })
        await see(card(page, `role-${role}`), 'through OpenRouter', { exact: true })
        await see(card(page, `role-${role}`), /calls this week/)
      }
      if (await page.getByTestId('background-work').count()) fail('background work should be on')
      await shoot(page, 'overview')
    })

    await step('Usage counts the calls and their cost; History names every change, and neither has a spending control', async () => {
      await go(page, 'Usage')
      const byRole = card(page, 'usage-by-role')
      await byRole.waitFor()
      const [headers, ...cells] = await byRole.getByRole('row').evaluateAll(all => all.map(row => [...row.children].map(cell => cell.textContent)))
      for (const header of ['Role', 'Calls', 'Failures', 'Limit refusals', 'Metered cost']) {
        if (!headers.includes(header)) fail(`Usage is missing its ${header} column`)
      }
      const rows = cells.map(row => Object.fromEntries(headers.map((header, index) => [header, row[index]])))
      if (rows.map(row => row.Role).join() !== 'Search,Ranking,Writer,Judge,All roles') fail(`unexpected usage rows: ${rows.map(row => row.Role).join()}`)
      for (const row of rows) {
        if (!(Number(row.Calls.replace(/,/g, '')) > 0)) fail(`${row.Role} shows no calls`)
        if (row['Limit refusals'] !== '0') fail(`${row.Role} shows an unexpected limit refusal: ${row['Limit refusals']}`)
      }
      // The failed test of the first Writer choice is counted as a failure.
      if (rows.find(row => row.Role === 'Writer').Failures === '0') fail('the failed Writer test is missing from Usage')
      const cost = rows.find(row => row.Role === 'All roles')['Metered cost']
      if (!/^(\$\d+\.\d\d|under \$0\.01)$/.test(cost)) fail(`unexpected total cost: ${cost}`)
      await see(card(page, 'usage-by-day'), 'Today')
      // The period and role switches only change what is shown; nothing here changes a setting.
      const main = page.getByRole('main')
      // The only button shows the chart as a table.
      const buttons = await main.getByRole('button').allTextContents()
      if (await main.locator('input, select, textarea').count() || buttons.some(name => name !== 'Table')) fail(`Usage should be read-only; it has ${buttons.join(', ')}`)
      await see(page, 'To limit spending, set a limit on the key at your provider.')
      await shoot(page, 'usage')
      await go(page, 'History')
      const history = card(page, 'history')
      for (const line of ['Search now uses voyageai/voyage-4-large', 'Ranking now uses voyageai/rerank-3', 'Judge now uses fixture/judge-large',
        'Turned background work on', 'Writer now uses fixture/writer-small', 'Connected OpenRouter',
        'Model rules now allow OpenRouter for Search', 'Model rules now allow OpenRouter for Ranking']) await see(history, line)
      // Judge calls the address Writer already opened, so it added no line.
      if (await history.getByText('Model rules now allow OpenRouter for Judge').count()) fail('an address already allowed was recorded again')
      if (await history.getByText('fails-its-test').count()) fail('the model that failed its test is in History')
      if (await history.getByText('Replaced the saved key').count()) fail('the refused key is in History')
      await shoot(page, 'history')
    })

    await step('Accounts has a card for every kind of account, each with its own way to connect', async () => {
      await go(page, 'Accounts')
      await card(page, 'account-openrouter').waitFor()
      const titles = await page.getByRole('main').getByRole('heading', { level: 3 }).evaluateAll(all => all.map(heading => heading.firstChild.textContent))
      // Vendor keys and Codex have no model to offer until connected, so they follow accounts with release choices.
      sameList(titles, ['OpenRouter', 'Claude subscription', 'Anthropic', 'Codex subscription', 'Gemini', 'Grok', 'OpenAI'], 'the account cards')
      for (const vendor of VENDORS) {
        await see(card(page, `account-${vendor.id}`), 'Not connected')
        await (await keyBox(card(page, `account-${vendor.id}`), vendor.name)).waitFor()
      }
      // Both subscriptions sign in from the same dialog; nothing is pasted by default.
      await button(card(page, 'account-claude-subscription'), 'Sign in').waitFor()
      const codex = card(page, 'account-codex-subscription')
      if (await codex.locator('input').count()) fail('Codex is signed in to, never pasted')
      await button(codex, 'Sign in').waitFor()
    })

    await step('each vendor refuses a wrong key before anything is saved, and connects one it accepts', async () => {
      for (const vendor of VENDORS) {
        const scope = card(page, `account-${vendor.id}`)
        await (await keyBox(scope, vendor.name)).fill(`bad-${vendor.id}-key-0123456789`)
        await button(scope, 'Connect').click()
        await see(scope, 'The provider did not accept this key, so it was not saved.')
        await see(scope, 'Not connected')
        await scope.getByLabel(`${vendor.name} key`).fill(vendorKey(vendor))
        await button(scope, 'Connect').click()
        await see(scope, 'Connected. The provider accepted this key')
        await see(scope, 'Connected', { exact: true })
        if (await scope.locator('input').count()) fail(`the ${vendor.name} key box should be gone once the key is saved`)
      }
      if ((await page.content()).includes('journey-openai-key')) fail('a saved vendor key is still in the page')
    })

    await step("Models offers each connected key's own models for Writer and Judge, and applies one after its test", async () => {
      await go(page, 'Models')
      await openRole(page, 'writer')
      const accounts = await card(page, 'role-writer').getByLabel('Account').locator('option').allTextContents()
      // Codex and the Claude subscription are not connected yet, so they cannot be picked.
      sameList(accounts.filter(name => name !== 'Choose an account'), ['Anthropic', 'Gemini', 'Grok', 'OpenAI', 'OpenRouter'], 'the accounts Writer can use')
      for (const role of ['writer', 'judge']) {
        for (const vendor of VENDORS) sameList(await offered(page, role, vendor.name), vendor.models, `${vendor.name} models for ${role}`)
      }
      const search = await (await openRole(page, 'search')).getByLabel('Account').locator('option').allTextContents()
      sameList(search, ['OpenRouter'], 'the accounts Search can use')
      const writer = card(page, 'role-writer')
      await writer.getByLabel('Account').selectOption({ label: 'OpenAI' })
      await writer.getByLabel('Model').selectOption({ label: 'gpt-4.1-mini' })
      // No price is kept for a vendor model, and no spending limit is offered here.
      await see(writer, 'Billed by OpenAI at its own prices. A spending limit is set on the key, at OpenAI.')
      await choose(page, 'writer', 'gpt-4.1-mini', { account: 'OpenAI' })
      await choose(page, 'judge', 'Gemini 3.8 Flash', { account: 'Gemini' })
      await see(card(page, 'in-use-writer'), 'gpt-4.1-mini through OpenAI')
      await see(card(page, 'in-use-judge'), 'Gemini 3.8 Flash through Gemini')
      await everyProjectUses(page, 'writer', 4)
      await everyProjectUses(page, 'judge', 4)
    })

    /** Test the saved key, try a replacement the vendor refuses, then replace it with one it accepts. */
    async function testAndReplace(vendor, role) {
      const scope = card(page, `account-${vendor.id}`)
      await see(scope, role, { exact: true })
      await button(scope, 'Test').click()
      await see(scope, 'The stored key works.')
      await button(scope, 'Replace').click()
      await scope.getByLabel(`${vendor.name} key`).fill(`bad-${vendor.id}-replacement-0123456789`)
      await button(scope, 'Test and save').click()
      await see(scope, 'The new key failed its live test. The key in use is unchanged.')
      await scope.getByLabel(`${vendor.name} key`).fill(vendorKey(vendor, 2))
      await button(scope, 'Test and save').click()
      await see(scope, 'Connected after a passing live test.')
      if (await scope.locator('input').count()) fail(`the ${vendor.name} key box should be gone once the new key is saved`)
    }

    await step('a vendor key in use can be tested, keeps working when a replacement is refused, and is replaced after a passing test', async () => {
      await go(page, 'Accounts')
      await testAndReplace(VENDORS[0], 'Writer')
      await testAndReplace(VENDORS[1], 'Judge')
      await go(page, 'Models')
      await choose(page, 'writer', 'grok-4.3', { account: 'Grok' })
      await choose(page, 'judge', 'Claude Haiku 5.5', { account: 'Anthropic' })
      await go(page, 'Accounts')
      await testAndReplace(VENDORS[2], 'Writer')
      await testAndReplace(VENDORS[3], 'Judge')
    })

    await step('removing a key no role uses changes nothing else; removing one in use makes its role say why, with a link to the fix', async () => {
      for (const vendor of VENDORS.slice(0, 2)) {
        const scope = card(page, `account-${vendor.id}`)
        await button(scope, 'Remove').click()
        await see(card(page, 'confirm'), 'No role uses it, so nothing else changes.')
        await button(card(page, 'confirm'), 'Remove').click()
        await see(scope, 'Not connected')
      }
      const grok = card(page, 'account-grok')
      await button(grok, 'Remove').click()
      await see(card(page, 'confirm'), 'Writer uses it and will stop working in every project')
      await button(card(page, 'confirm'), 'Remove').click()
      await see(grok, 'Not connected')
      await go(page, 'Models')
      await see(page, 'Writer needs attention')
      const writer = card(page, 'role-writer')
      await see(writer, 'No key is connected for the Grok account.')
      await writer.getByRole('link', { name: 'Fix Grok in Accounts' }).click()
      await page.getByRole('heading', { name: 'Accounts', level: 2 }).waitFor()
      await (await keyBox(grok, 'Grok')).fill(vendorKey(VENDORS[2], 3))
      await button(grok, 'Connect').click()
      await see(grok, 'Connected', { exact: true })
      await go(page, 'Models')
      await see(page, "Memory's models are working")
      await see(card(page, 'role-writer'), 'grok-4.3', { exact: true })
      await see(card(page, 'role-writer'), 'through Grok', { exact: true })
      await see(card(page, 'role-judge'), 'Claude Haiku 5.5', { exact: true })
      await see(card(page, 'role-judge'), 'through Anthropic', { exact: true })
    })

    await step('Codex sign-in shows a link and a code, says when the code runs out, and can be cancelled', async () => {
      await go(page, 'Accounts')
      const codex = card(page, 'account-codex-subscription')
      const first = await startSignIn(page, codex, 'Sign in')
      await see(first.dialog, 'Waiting for you to approve. This page finishes by itself.')
      await shoot(page, 'codex-sign-in')
      // Nobody approves: the code runs out, and the page says so by itself.
      await see(first.dialog, 'The code ran out before it was approved. Get a new code and try again.')
      if (await first.dialog.getByTestId('device-code').count()) fail('a code that ran out is still shown')
      await button(first.dialog, 'Get a new code').click()
      await first.dialog.getByTestId('device-code').filter({ hasNotText: first.code }).waitFor({ timeout: 30_000 })
      await button(first.dialog, 'Cancel').click()
      await first.dialog.waitFor({ state: 'detached' })
      await page.waitForFunction(() => fetch('api/settings/v1/accounts/codex-subscription/login').then(response => response.json()).then(reply => reply.login.state === 'none'))
      await see(codex, 'Not connected')
    })

    await step('once the owner approves in their own browser, the Codex sign-in finishes by itself', async () => {
      const codex = card(page, 'account-codex-subscription')
      const { dialog } = await startSignIn(page, codex, 'Sign in')
      approveSignIn()
      await see(dialog, 'Signed in. Codex subscription is connected.')
      await dialog.waitFor({ state: 'detached' })
      await see(codex, 'Connected', { exact: true })
      await see(codex, 'It renews by itself')
      const login = await page.evaluate(() => fetch('api/settings/v1/accounts/codex-subscription/login').then(response => response.text()))
      if (/JRNY-|refresh|access_token/.test(login)) fail('the service still sends the code or the login after the sign-in')
      await go(page, 'Models')
      // The sign-in's own list has two of the models this release knows.
      sameList(await offered(page, 'writer', 'Codex subscription'), ['Future Codex model', 'GPT-5.5', 'GPT-6 Sol', 'GPT-6.1 Terra'], "the Codex sign-in's models")
      const writer = card(page, 'role-writer')
      await writer.getByLabel('Model').selectOption({ label: 'GPT-6 Sol' })
      await see(writer, 'Costs included in the subscription.')
      await choose(page, 'writer', 'GPT-6 Sol', { account: 'Codex subscription' })
      await see(card(page, 'in-use-writer'), 'GPT-6 Sol through Codex subscription')
      await go(page, 'Accounts')
      await see(codex, 'Writer', { exact: true })
      await button(codex, 'Test').click()
      await see(codex, 'The stored sign-in works.')
    })

    await step('when Codex ends the sign-in, Overview says so and one button signs in again', async () => {
      // The provider refuses the stored login on the next call, as after a sign-out everywhere.
      writeFileSync(join(control, 'exec'), 'revoked')
      await go(page, 'Models')
      const writer = await openRole(page, 'writer')
      await button(writer, 'Test').click()
      await see(writer, 'Nothing in use was changed.')
      writeFileSync(join(control, 'exec'), 'ok')
      await go(page, 'Accounts')
      await see(card(page, 'account-codex-subscription'), 'Sign in again', { exact: true })
      await see(card(page, 'account-codex-subscription'), 'Codex subscription signed this install out')
      await go(page, 'Models')
      await see(page, 'Writer needs attention')
      await see(card(page, 'role-writer'), 'Codex subscription no longer accepts this sign-in. Sign in again to keep using its models.')
      const lost = card(page, 'signed-out-codex-subscription')
      await see(lost, 'Codex subscription needs you to sign in again')
      await see(lost, 'Writer is waiting')
      await shoot(page, 'overview-sign-in-again')
      // One click: the link and the code open right here.
      const { dialog } = await startSignIn(page, lost, 'Sign in again')
      approveSignIn()
      await see(dialog, 'Signed in. Codex subscription is connected.')
      await dialog.waitFor({ state: 'detached' })
      await lost.waitFor({ state: 'detached' })
      await see(page, "Memory's models are working")
      await button(await openRole(page, 'writer'), 'Test').click()
      await see(card(page, 'role-writer'), 'Test passed')
    })

    /** Open the Claude sign-in and wait for Claude's own link; the owner opens it in a new tab. */
    async function startClaude(scope, name) {
      await button(scope, name).click()
      const dialog = card(page, 'device-login')
      const link = dialog.getByTestId('device-link')
      await link.waitFor({ timeout: 30_000 })
      if (!/^https:\/\/claude\.com\/cai\/oauth\/authorize\?/.test(await link.getAttribute('href'))) fail(`the Claude sign-in shows another link: ${await link.getAttribute('href')}`)
      const opened = page.context().waitForEvent('page')
      await link.click()
      await (await opened).close()
      return dialog
    }

    await step('a Claude subscription signs in by link and code, with no command line, and runs the Judge', async () => {
      await go(page, 'Accounts')
      const claude = card(page, 'account-claude-subscription')
      await see(claude, 'For your own install only.')
      // A code Claude does not accept connects nothing.
      let dialog = await startClaude(claude, 'Sign in')
      await dialog.getByLabel(/Paste the code Claude shows/).fill('bad-journey-code')
      await button(dialog, 'Connect').click()
      await see(dialog, 'Claude did not accept that code.')
      await button(dialog, 'Close').click()
      await dialog.waitFor({ state: 'detached' })
      await see(claude, 'Not connected')
      dialog = await startClaude(claude, 'Sign in')
      await shoot(page, 'claude-sign-in')
      await dialog.getByLabel(/Paste the code Claude shows/).fill('journey-code#journey-state')
      await button(dialog, 'Connect').click()
      await see(dialog, 'Signed in. Claude subscription is connected.')
      await dialog.waitFor({ state: 'detached' })
      await see(claude, 'Not checked yet')
      if (/sk-ant-oat01|journey-code/.test(await page.content())) fail('the code or the token is still in the page')
      const login = await page.evaluate(() => fetch('api/settings/v1/accounts/claude-subscription/login').then(response => response.text()))
      if (/sk-ant|oauth\/authorize/.test(login)) fail('the service still sends the link or the token after the sign-in')
      await go(page, 'Models')
      await choose(page, 'judge', 'claude-sonnet-5-5', { account: 'Claude subscription' })
      await see(card(page, 'in-use-judge'), 'claude-sonnet-5-5 through Claude subscription')
      await go(page, 'Accounts')
      await see(claude, 'Connected', { exact: true })
      await see(claude, 'Judge', { exact: true })
      // Anthropic is no longer in use: its key can go without touching a role.
      const anthropic = card(page, 'account-anthropic')
      await button(anthropic, 'Remove').click()
      await see(card(page, 'confirm'), 'No role uses it, so nothing else changes.')
      await button(card(page, 'confirm'), 'Remove').click()
      await see(anthropic, 'Not connected')
      await shoot(page, 'accounts-every-kind', { fullPage: true })
    })

    await step('a tested Codex backup can protect the Claude Judge without changing its primary', async () => {
      await go(page, 'Models')
      // The preceding step changed the primary for every project. Let that
      // propagation commit before testing another draft on the same assignments.
      await everyProjectUses(page, 'judge', 4)
      const judge = await openRole(page, 'judge')
      const fallback = card(page, 'fallback-judge')
      await see(fallback, 'Disabled.')
      if (await button(fallback, 'Use tested choice as backup').isEnabled()) fail('backup enabled without a tested choice')
      await judge.getByLabel('Account').selectOption({ label: 'Codex subscription' })
      await judge.getByLabel('Model').selectOption({ label: 'GPT-6.1 Terra' })
      await see(judge, 'Not tested yet.')
      const backupRequests = []
      const observeBackup = response => {
        const path = new URL(response.url()).pathname
        if (path.includes('/roles/judge')) backupRequests.push({ method: response.request().method(), path, status: response.status() })
      }
      page.on('response', observeBackup)
      const testedReply = page.waitForResponse(response => response.request().method() === 'POST' &&
        new URL(response.url()).pathname.endsWith('/roles/judge/test'))
      await button(judge, 'Test').click()
      const testedResponse = await testedReply.catch(async error => {
        fail(`Codex backup test response missing: ${error.message.split('\n')[0]}; card: ${await judge.innerText()}; requests: ${JSON.stringify(backupRequests)}; fixture calls: ${JSON.stringify(asked(join(control, 'log')))}`)
      })
      page.off('response', observeBackup)
      const tested = await testedResponse.json()
      if (!testedResponse.ok() || !tested.verified) fail(`Codex backup test failed: ${JSON.stringify({ status: testedResponse.status(), message: tested.message, checks: tested.checks })}`)
      await see(judge, 'Test passed').catch(async () => fail(`Codex backup test passed but the page did not update: ${JSON.stringify({ draft: tested.role?.draft, visible: await judge.innerText() })}`))
      await button(fallback, 'Use tested choice as backup').click()
      await see(fallback, 'The backup is on standby.')
      await see(card(page, 'in-use-judge'), 'claude-sonnet-5-5 through Claude subscription')
      const view = await page.evaluate(() => fetch('api/settings/v1/roles/judge/fallback').then(r => r.json()))
      if (view.contract !== 'memory.background-fallback.v1' || view.configurations.length !== 3 ||
          view.configurations.some(c => !c.enabled || c.backup.model !== 'gpt-6.1-terra')) fail('backup roles are incomplete')
      // Browser status fixtures; the disposable-database tests independently
      // exercise the circuit states that produce these content-free replies.
      let circuit = 'backup'
      const routePattern = '**/api/settings/v1/roles/judge/fallback'
      await page.route(routePattern, async route => {
        if (route.request().method() !== 'GET') return route.continue()
        const response = await route.fetch()
        const data = await response.json()
        data.configurations = data.configurations.map(c => ({ ...c, state: circuit }))
        data.attempts = [{ id: 'synthetic-attempt', provider: 'codex-subscription', model: 'gpt-6.1-terra', state: 'succeeded',
          routing: { position: 1, reason: 'quota' }, failure: null, at: '2026-10-25T12:00:00Z' }]
        await route.fulfill({ response, json: data })
      })
      await see(fallback, 'The primary account is paused.')
      await fallback.getByText('Recent background attempts', { exact: true }).click()
      await see(fallback, 'codex-subscription / gpt-6.1-terra: succeeded (backup: quota)')
      circuit = 'waiting'
      await see(fallback, 'Both accounts are paused.')
      await page.unroute(routePattern)
      await button(fallback, 'Disable backup').click()
      await see(fallback, 'Disabled.')
      await see(card(page, 'in-use-judge'), 'claude-sonnet-5-5 through Claude subscription')
      await button(judge, 'Discard').click()
    })

    await step('the stand-in providers were really asked, and Overview, Usage and History show every account', async () => {
      const vendors = asked(vendorLog)
      for (const line of ['openai models', 'gemini models', 'grok models', 'anthropic models', 'openai GET refused', 'anthropic GET refused',
        'openai generate gpt-4.1-mini', 'gemini generate gemini-3.8-flash', 'grok generate grok-4.3', 'anthropic generate claude-haiku-5-5']) {
        if (!vendors.includes(line)) fail(`the stand-in vendor servers were never asked: ${line}`)
      }
      const runs = asked(join(control, 'log'))
      for (const line of ['codex login 1', 'codex approved 3', 'codex approved 4', 'codex models', 'codex exec gpt-6-sol ok', 'codex exec gpt-6-sol revoked', 'codex exec gpt-6.1-terra ok',
        'claude login 1', 'claude refused 1', 'claude login 2', 'claude approved 2', 'claude run claude-sonnet-5-5']) {
        if (!runs.includes(line)) fail(`the stand-in executables were never run for: ${line}`)
      }
      if (runs.includes('codex approved 1') || runs.includes('codex approved 2')) fail('a sign-in that ran out or was cancelled was stored')
      await go(page, 'Models')
      await see(card(page, 'role-writer'), 'GPT-6 Sol', { exact: true })
      await see(card(page, 'role-writer'), 'through Codex subscription', { exact: true })
      await see(card(page, 'role-judge'), 'claude-sonnet-5-5', { exact: true })
      await see(card(page, 'role-judge'), 'through Claude subscription', { exact: true })
      // Subscription calls are counted and never priced.
      await see(card(page, 'role-writer'), 'Included', { exact: true })
      await go(page, 'History')
      const history = card(page, 'history')
      for (const line of ['Signed in to Codex subscription', 'Writer now uses gpt-6-sol', 'Judge now uses claude-sonnet-5-5', 'Connected Claude subscription',
        'Removed Anthropic', 'Removed Grok', 'Connected OpenAI', 'Replaced the saved key for Gemini', 'Writer now uses grok-4.3', 'Judge now uses gemini-3.8-flash']) await see(history, line)
      if (await history.getByText('Signed in to Codex subscription').count() !== 2) fail('History should name both Codex sign-ins, and neither the one that ran out nor the cancelled one')
    })

    await step('every page fits a phone with no sideways scrolling', async () => {
      await page.setViewportSize({ width: 390, height: 780 })
      for (const name of ['Models', 'Accounts', 'Usage', 'History']) {
        await go(page, name)
        await page.locator('.st-card').first().waitFor()
        const overflow = await page.evaluate(() => document.scrollingElement.scrollWidth - window.innerWidth)
        if (overflow > 1) fail(`${name} is ${overflow}px wider than the phone`)
        if (name === 'Models') await shoot(page, 'phone-models', { fullPage: true })
      }
      await page.setViewportSize({ width: 1280, height: 860 })
    })

    await step('sign out ends the session; a wrong password is refused; the right one opens the site again', async () => {
      await page.getByRole('button', { name: 'Sign out' }).click()
      await see(page, 'You signed out.')
      await shoot(page, 'sign-in')
      const status = await page.evaluate(() => fetch('api/settings/v1/overview').then(response => response.status))
      if (status !== 401) fail(`a signed-out browser reached the settings API (${status})`)
      await page.getByLabel('Password').fill('not the password')
      await page.getByRole('button', { name: 'Sign in' }).click()
      await see(page, 'That password is not right. Try again.')
      await page.getByLabel('Password').fill(PASSWORD)
      await page.getByRole('button', { name: 'Sign in' }).click()
      // Signing in returns to the page that was open.
      await page.getByRole('heading', { name: 'History', level: 2 }).waitFor()
      await go(page, 'Models')
      await see(page, "Memory's models are working")
      await page.getByRole('button', { name: 'Sign out' }).click()
      await see(page, 'You signed out.')
    })

    await step('the agent API on its own address serves none of the settings site', async () => {
      const response = await fetch(`${service.api}/api/settings/v1/session`)
      if (response.status !== 404) fail(`the agent API answered a settings route (${response.status})`)
    })

    await context.close()
    if (problems.length) fail(`the browser reported problems:\n  ${[...new Set(problems)].join('\n  ')}`)
    console.log(`Settings journey passed: ${steps.length} steps${screenshots ? `; screenshots saved to ${screenshots}` : ''}.`)
  } finally {
    await browser.close()
  }
}

main().catch(error => { console.error(`Settings journey failed: ${error.message}`); process.exit(1) })

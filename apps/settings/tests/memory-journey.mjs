#!/usr/bin/env node
// Every memory screen in a real browser against a real memory service, twice:
// signed in at the site (standalone), and framed by a stand-in ADE page that
// signs the frame in with a one-time ticket (embedded, docs/specs/memory-embed.md).
//
//   node tests/memory-journey.mjs --state FILE --ade-port PORT [--screenshots DIR] [--report FILE]
//
// It runs after tests/journey.mjs on the same service: that journey set the
// owner's password, connected models and left the browser signed out. FILE is
// what `memory-fixture-settings` wrote; PORT is the loopback port the fixture
// was told may frame the site. `scripts/dev/settings_journey.py` runs both.
import { begin as junitBegin, result as junitResult } from './junit.mjs'
import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs'
import { execFileSync } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { createServer } from 'node:http'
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
/** What a screen says when this service does not answer it: a plain line, or the banner naming the card that adds it. */
const NOT_OFFERED = /This memory service does not offer this yet\.|This needs a memory service update/
/**
 * Every memory screen: its menu entry, the tab inside that page (Library's
 * Pointers and How-tos, Ask memory's Session start), its heading, and where
 * the address must point. `name` tells apart screens behind one menu entry.
 */
const SCREENS = [
  { link: 'Home', heading: 'Home', page: 'memory/overview' },
  { link: 'Library', heading: 'Library', page: 'memory/library' },
  { name: 'Pointers', link: 'Library', tab: 'Pointers', heading: 'Library', page: 'memory/pointers' },
  { name: 'How-tos', link: 'Library', tab: 'How-tos', heading: 'Library', page: 'memory/procedures' },
  { link: 'Review', heading: 'Review', page: 'memory/review' },
  { link: 'Graph', heading: 'Graph', page: 'memory/graph' },
  { link: 'Ask memory', heading: 'Ask memory', page: 'memory/recall' },
  { name: 'Session start', link: 'Ask memory', tab: 'Session start', heading: 'Ask memory', page: 'memory/context' },
  { link: 'Health', heading: 'Health', page: 'memory/health' },
  { link: 'Quality', heading: 'Quality', page: 'memory/health', record: 'quality' },
  { link: 'Connected agents', heading: 'Connected agents', page: 'memory/clients' },
  { link: 'Capture & privacy', heading: 'Capture & privacy', page: 'memory/privacy' },
  { link: 'Storage & recovery', heading: 'Storage & recovery', page: 'memory/backups' },
  { link: 'Your data', heading: 'Your data', page: 'memory/data' },
]
const named = name => SCREENS.find(screen => (screen.name ?? screen.link) === name)

/** What a screen the service answers shows on a fresh install (EX-63). */
const SERVICE_DATA = {
  'Storage & recovery': ['Active schedule: off', 'Keep 14 backups', 'No backups yet.'],
  'Your data': ['No export or erasure jobs yet.'],
}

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
/** Where the journey is looking, so a failed step can say what was on screen. */
let looking
async function step(name, run) {
  const started = Date.now()
  junitBegin(name)
  try { await run() } catch (error) {
    const shown = looking ? await looking.locator('main').innerText({ timeout: 2000 }).catch(() => '') : ''
    error.message = `${name}: ${error.message}${shown ? `\n  on screen: ${shown.replace(/\s+/g, ' ').slice(0, 700)}` : ''}`
    junitResult('apps/settings/tests/memory-journey.mjs', name, started, error)
    throw error
  }
  junitResult('apps/settings/tests/memory-journey.mjs', name, started)
  steps.push(name)
  console.log(`  ok  ${name} (${Date.now() - started} ms)`)
}

/**
 * The stand-in ADE: a page on its own origin that frames the memory site, and
 * a server that buys tickets with the ADE's service credential. The page never
 * sees that credential, as in the real ADE.
 */
function standInAde(service, port) {
  const site = new URL(service.site).origin
  const page = `<!doctype html><html><head><meta charset="utf-8"><title>Stand-in ADE</title>
<style>html,body{margin:0;height:100%;background:#223}iframe{display:block;width:100%;height:100%;border:0}</style></head>
<body><script>
const SITE = ${JSON.stringify(site)}
const CHANNEL = 'tricktic.memory.embed'
const query = new URLSearchParams(location.search)
window.heard = []
window.tickets = 0
const frame = document.createElement('iframe')
frame.title = 'Memory'
// Like the ADE, show and focus the frame only after the ticket is accepted.
frame.style.visibility = 'hidden'
frame.src = SITE + (query.get('path') ?? '/embed/')
const tell = message => frame.contentWindow.postMessage({ channel: CHANNEL, version: 1, ...message }, SITE)
window.tell = tell
const ticket = async () => { window.tickets += 1; return (await (await fetch('/ticket')).json()).ticket }
window.addEventListener('message', async event => {
  if (event.source !== frame.contentWindow || event.origin !== SITE || event.data?.channel !== CHANNEL) return
  window.heard.push(event.data)
  if (event.data.type === 'ready') tell({
    type: 'init', ticket: await ticket(), theme: query.get('theme') ?? 'light', project: query.get('project') ?? undefined,
    session_id: 'journey-session', location: { page: query.get('page') ?? 'memory/overview' },
  })
  if (event.data.type === 'signed-in' && frame.style.visibility === 'hidden') setTimeout(() => { frame.style.visibility = 'visible'; frame.focus() }, 100)
  if (event.data.type === 'ticket-needed') tell({ type: 'ticket', ticket: await ticket() })
})
document.body.append(frame)
</script></body></html>`
  const server = createServer(async (request, response) => {
    const url = new URL(request.url, 'http://ade')
    if (url.pathname === '/ticket') {
      const origin = `http://${request.headers.host}`
      const reply = await fetch(`${service.api}/api/v1/memory/ade/embed-ticket`, {
        method: 'POST',
        headers: { authorization: `Bearer ${service.ade_token}`, 'content-type': 'application/json' },
        body: JSON.stringify({ contract_version: 'tricktic.memory.embed.v1', origin }),
      })
      response.writeHead(reply.status, { 'content-type': 'application/json', 'cache-control': 'no-store' })
      response.end(await reply.text())
      return
    }
    response.writeHead(url.pathname === '/' ? 200 : 404, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' })
    response.end(url.pathname === '/' ? page : 'Not found')
  })
  return new Promise((done, refuse) => {
    server.once('error', refuse)
    server.listen(port, '127.0.0.1', () => done(server))
  })
}

async function main() {
  const statePath = option('--state') ?? fail('usage: node tests/memory-journey.mjs --state FILE --ade-port PORT [--screenshots DIR]')
  const service = JSON.parse(readFileSync(statePath, 'utf8'))
  const adePort = Number(option('--ade-port')) || fail('--ade-port is required')
  const base = service.site
  const origin = new URL(base).origin
  const ade = `http://127.0.0.1:${adePort}`
  if (service.embed_origin !== ade) fail(`the service allows ${service.embed_origin} to frame it, not ${ade}`)
  const browser = await chromium.launch({ executablePath: findChromium(), args: ['--no-sandbox', '--disable-dev-shm-usage'] })
  const servers = []
  const problems = []
  /** What each screen showed, for the report at the end. */
  const seen = { standalone: {}, embedded: {} }
  /** Screens that showed a failure; every screen is visited before the journey stops for them. */
  const broken = []
  const report = []
  /** Every request the service refused, to explain a screen that shows a failure. */
  const refused = []
  const stopIfBroken = () => { if (broken.length) fail(`\n  ${broken.join('\n  ')}\n  refused requests:\n    ${[...new Set(refused)].join('\n    ')}`) }

  /** An agent session's save through the agent API with the host credential. */
  async function agentSaves(project, key, content, kind = 'semantic') {
    const response = await fetch(`${service.api}/api/memory/v1/host/write`, {
      method: 'POST',
      headers: {
        authorization: `Bearer ${service.host_token}`, 'content-type': 'application/json', 'x-memory-scope': `project:${project}`,
        'x-memory-contract': 'ade.memory.facade.v1', 'idempotency-key': key,
      },
      body: JSON.stringify({ tool: 'remember', agent: 'claude', arguments: { content, kind } }),
    })
    if (response.status !== 200) fail(`the agent API refused a save in ${project} (${response.status})`)
  }

  function watch(page, framed = false) {
    page.on('pageerror', error => problems.push(`page error: ${error.message}`))
    page.on('console', message => { if (message.type() === 'error' && !message.text().startsWith('Failed to load resource')) problems.push(`console error: ${message.text()}`) })
    page.on('request', request => {
      const url = request.url()
      const allowed = url.startsWith(origin) || (framed && url.startsWith(ade)) || url.startsWith('data:') || url.startsWith('blob:')
      if (!allowed) problems.push(`request left the site: ${url}`)
    })
    page.on('response', response => {
      const url = new URL(response.url())
      if (url.origin !== origin) return
      if (response.status() >= 400) refused.push(`${response.status()} ${response.request().method()} ${url.pathname}${url.search}`)
      if (response.status() >= 500 && response.status() !== 503) problems.push(`the service failed: ${response.status()} ${response.url()}`)
      const path = url.pathname
      const embedded = path.startsWith('/embed/')
      for (const [name, value] of Object.entries(SECURITY_HEADERS)) {
        const got = response.headers()[name]
        if (!embedded) { if (got !== value) problems.push(`${path} came without the site's ${name}`); continue }
        // Under /embed/ the same policy, except that the stand-in ADE and nobody else may frame it.
        if (name === 'x-frame-options') { if (got !== undefined) problems.push(`${path} forbids every frame`); continue }
        const expected = name === 'content-security-policy' ? value.replace("frame-ancestors 'none'", `frame-ancestors ${ade}`) : value
        if (got !== expected) problems.push(`${path} came with the wrong ${name}`)
      }
      if ((path.startsWith('/api/') || path.startsWith('/embed/api/')) && response.headers()['cache-control'] !== 'no-store') problems.push(`${path} may be stored by the browser`)
    })
    return page
  }
  const see = (scope, text, options = {}) => scope.getByText(text, options).first().waitFor({ state: 'visible', timeout: 30_000 })
  async function shoot(page, name, options = {}) {
    if (!screenshots) return
    mkdirSync(screenshots, { recursive: true })
    await page.screenshot({ path: join(screenshots, `${name}.png`), ...options })
    await savePageText(page, join(screenshots, `${name}.png`))
  }

  /**
   * Open one screen from the menu and wait until it has said what it has to
   * say: data, or a plain "not offered". A failure card, an error line or a
   * screen still loading after its requests finished fails the journey.
   */
  async function settled(scope, page) {
    // Some screens wait a moment before they ask, so quiet twice, then no "Loading…" left.
    for (let turn = 0; turn < 40; turn += 1) {
      await page.waitForLoadState('networkidle')
      await page.waitForTimeout(350)
      await page.waitForLoadState('networkidle')
      if (!/\b(Loading|Checking)\b[^.\n]*…/.test(await scope.locator('main').innerText())) return
    }
    fail('a screen never finished loading')
  }
  /** Open a screen from the menu, and its tab when it is one. */
  async function open(scope, screen) {
    await scope.getByRole('link', { name: screen.link, exact: true }).click()
    if (screen.tab) await scope.getByRole('tab', { name: screen.tab, exact: true }).click()
    await scope.getByRole('heading', { name: screen.heading, level: 2 }).first().waitFor({ timeout: 30_000 })
  }
  async function visit(scope, page, screen, mode) {
    const name = screen.name ?? screen.link
    await open(scope, screen)
    await settled(scope, page)
    const address = await scope.locator('body').evaluate(() => window.location.hash)
    if (!address.startsWith(`#/${screen.page}`)) fail(`${name} opened at ${address}`)
    if (screen.record && !address.includes(`record=${screen.record}`)) fail(`${name} opened at ${address}`)
    if (!/[?&]binding=[0-9a-f-]{36}/.test(address)) fail(`${name} lost the project: ${address}`)
    const current = await scope.getByRole('link', { name: screen.link, exact: true }).getAttribute('aria-current')
    if (current !== 'page') fail(`the menu does not mark ${screen.link} as the open page for ${name}`)
    const body = await scope.locator('main').innerText()
    report.push({ mode, screen: name, text: body.slice(0, 2500) })
    const failures = await scope.locator('.memory-error, .window-sheet[data-error]').allInnerTexts()
    if (failures.length) broken.push(`${name} (${mode}) shows a failure: ${failures.join(' | ').replace(/\s+/g, ' ').slice(0, 300)}`)
    if (/Memory hit a problem|What was on screen was cleared/.test(body)) broken.push(`${name} (${mode}) did not stay open`)
    // EX-63: these two screens are answered by the service now, not "not offered".
    for (const text of SERVICE_DATA[name] ?? []) {
      if (!body.includes(text)) broken.push(`${name} (${mode}) does not show the service's answer: missing "${text}"`)
    }
    seen[mode][name] = NOT_OFFERED.test(body) ? 'says what this service does not offer' : 'shows this service\'s data'
    return body
  }

  try {
    // ------------------------------------------------------------ standalone
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, colorScheme: 'dark', deviceScaleFactor: 1 })
    const page = watch(await context.newPage())
    looking = page
    let alpha
    let own
    let ownerId

    await step('an agent saves two facts; the owner signs in and lands where the address says', async () => {
      await agentSaves('journey-alpha', 'memory-journey-1', 'The deploy script needs the staging flag before it runs migrations.')
      await agentSaves('journey-alpha', 'memory-journey-2', 'Integration tests use a scratch database and never the shared one.')
      await page.goto(`${base}#/memory/library`)
      await page.getByLabel('Password').fill(PASSWORD)
      await page.getByRole('button', { name: 'Sign in' }).click()
      await page.getByRole('heading', { name: 'Library', level: 2 }).waitFor()
      // No project in the address: the owner's own memory is chosen and written into it.
      await page.waitForFunction(() => /[?&]binding=/.test(window.location.hash))
      const projects = await page.getByLabel('Project').locator('option:not([disabled])').allInnerTexts()
      for (const name of ['Your own memory (every project)', 'journey-alpha', 'journey-beta']) {
        if (!projects.includes(name)) fail(`the project list is missing "${name}": ${projects.join(', ')}`)
      }
      const listed = await page.evaluate(() => fetch('api/memory/v1/bindings').then(response => response.json()))
      alpha = listed.items.find(item => item.scope.upstream_project_id === 'journey-alpha')?.scope.binding_id ?? fail('journey-alpha is not listed')
      const ownScope = listed.items.find(item => item.scope.scope_type === 'global_user')?.scope ?? fail('the owner\'s own memory is not listed')
      own = ownScope.binding_id
      ownerId = ownScope.upstream_project_id
      if (!page.url().includes(`binding=${own}`)) fail('the site did not open on the owner\'s own memory')
      if (JSON.stringify(listed).match(/token|password|secret/i)) fail('the project list carries a credential')
      await page.getByLabel('Project').selectOption({ label: 'journey-alpha' })
      await page.waitForFunction(id => window.location.hash.includes(`binding=${id}`), alpha)
    })

    await step('every memory screen opens from the menu and says what this service offers', async () => {
      for (const screen of SCREENS) {
        await visit(page, page, screen, 'standalone')
        await shoot(page, `memory-${(screen.name ?? screen.link).toLowerCase().replace(/[^a-z]+/g, '-')}`)
      }
      stopIfBroken()
    })

    await step('the owner changes project A/B settings and the account default on Quality', async () => {
      await visit(page, page, named('Quality'), 'standalone')
      const account = page.getByRole('form', { name: 'Account default for new projects' })
      const project = page.getByRole('form', { name: 'A/B test for journey-alpha' })
      for (const [form, button, share] of [[account, 'Save account default', '10'], [project, 'Save project A/B settings', '20']]) {
        await form.getByLabel('Enable A/B test').check()
        await form.getByLabel('Holdout share (%)').fill(share)
        await form.getByRole('button', { name: button }).click()
        await form.getByText(`Current status: On · holdout ${share}%.`, { exact: true }).waitFor()
      }
      await page.reload()
      await account.getByText('Current status: On · holdout 10%.', { exact: true }).waitFor()
      await project.getByText('Current status: On · holdout 20%.', { exact: true }).waitFor()
      // Restore the fixture's defaults for the other journeys.
      for (const [form, button] of [[account, 'Save account default'], [project, 'Save project A/B settings']]) {
        await form.getByLabel('Enable A/B test').uncheck()
        await form.getByRole('button', { name: button }).click()
        await form.getByText(/Current status: Off/).waitFor()
      }
      stopIfBroken()
    })

    await step('Quality shows the pooled account score, each project, the checked share and what helped', async () => {
      await visit(page, page, named('Quality'), 'standalone')
      const card = page.getByRole('region', { name: 'Memory scorecard' })
      const account = card.getByRole('region', { name: 'Account score' })
      await account.getByRole('heading', { name: 'Account', level: 3 }).waitFor({ timeout: 30_000 })
      await account.getByText(/^All projects pooled/).waitFor()
      // Scorecard v5 words: a clear verdict, can't tell counted neither way, and a checked share.
      const evidence = account.locator('.memory-score-evidence')
      await evidence.getByText(/^Last \d+ days: \d+ recalled memor(y|ies) judged with a clear verdict/).waitFor()
      await evidence.getByText(/couldn't tell; those count neither way/).waitFor()
      await evidence.getByText(/^(Automatic memory, last 7 days: \d+ shown\. Checked with a clear verdict: \d+ \(\d+% coverage\)|No automatic item output was confirmed)/).waitFor()
      if (await account.getByText(/earlier scorecard definitions/).count()) fail('a live report is labelled with earlier definitions')
      const rows = card.locator('.ui-project-row > summary')
      if (!(await rows.count())) fail('the scorecard lists no project')
      for (const row of await rows.allTextContents()) {
        if (!/· (helping \d|helping: not enough yet \(\d+ of \d+\)|helping not available|not available)/.test(row)) fail(`a project row does not say how it is helping: ${row}`)
      }
      stopIfBroken()
    })

    await step('Review opens and searches its own page; what the agent saved is in the Library and opens', async () => {
      await page.getByRole('link', { name: 'Home', exact: true }).click()
      await page.getByRole('heading', { name: 'Home', level: 2 }).waitFor()
      await page.waitForLoadState('networkidle')
      await visit(page, page, named('Review'), 'standalone')
      // The review queue lists by status; its search box narrows the loaded page and is not sent to the service.
      await page.getByLabel('Search this page of the queue').first().fill('no such words anywhere')
      await settled(page, page)
      if (await page.locator('.memory-error').count()) fail('searching the review queue shows a failure')
      await visit(page, page, named('Library'), 'standalone')
      // This install keeps what its agents save; the Library lists it, newest first.
      const rows = page.locator('[data-memory-id]')
      if (await rows.count() < 2) fail(`the Library lists ${await rows.count()} memories after an agent saved two`)
      await rows.first().click()
      await page.waitForFunction(() => /[?&]item=/.test(window.location.hash))
      await settled(page, page)
      const failures = await page.locator('.memory-error').allInnerTexts()
      if (failures.length) fail(`the memory's own page shows a failure: ${failures.join(' | ').slice(0, 300)}`)
      const detail = await page.locator('main').innerText()
      if (!/Integration tests use a scratch database|The deploy script needs the staging flag/.test(detail)) fail('the memory\'s own page does not show what the agent saved')
      stopIfBroken()
      // Escape returns to the list, as in the ADE's window.
      await page.keyboard.press('Escape')
      await page.waitForFunction(() => !/[?&]item=/.test(window.location.hash))
      await page.getByRole('heading', { name: 'Library', level: 2 }).waitFor()
    })

    await step('an agent recalls; Health and Ask memory list the delivery, alarm settings save and the scoreboard answers', async () => {
      // EX-67: a real delivery through the agent API, as a session's recall makes it.
      const recalled = await fetch(`${service.api}/api/memory/v1/mcp`, {
        method: 'POST',
        headers: {
          authorization: `Bearer ${service.host_token}`, 'content-type': 'application/json', 'x-memory-scope': 'project:journey-alpha',
          'x-memory-contract': 'ade.memory.facade.v1',
        },
        body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'recall', arguments: { query: 'deploy script staging flag migrations' } } }),
      })
      if (recalled.status !== 200) fail(`the agent API refused a recall (${recalled.status})`)
      const api = (path) => page.evaluate(([path, id]) => fetch(`api/memory/v1/${path}`, { headers: { 'X-Memory-Binding': id } })
        .then(response => response.json().then(body => ({ status: response.status, body }))), [path, alpha])
      const deliveries = await api('injections?limit=50')
      if (deliveries.status !== 200) fail(`the delivery ledger answered ${deliveries.status}`)
      const delivered = deliveries.body.injections.filter(row => row.purpose === 'user' && row.delivery === 'on_demand')
      if (!delivered.length || !delivered.every(row => typeof row.memory_item_id === 'string')) fail('the agent\'s recall is not in the delivery ledger')
      if (typeof deliveries.body.snapshot_revision !== 'string') fail('the delivery ledger page is not bound to a snapshot')

      // Health: the delivery history and the write history open without a failure.
      await visit(page, page, SCREENS.find(screen => screen.link === 'Health'), 'standalone')
      await page.getByRole('button', { name: 'Open delivery history' }).click()
      const ledger = page.getByRole('region', { name: 'Delivery and write activity' })
      await see(ledger, 'Delivered for recall')
      await see(ledger, 'Recorded user purpose; outcome quality unverified')
      await see(ledger, 'Snapshot-bound page.')
      await ledger.getByRole('button', { name: 'Show write activity' }).click()
      await settled(page, page)
      if (await ledger.locator('.memory-error').count()) fail('the write history shows a failure')

      // Health: the alarm settings are stored for this project and survive a reload.
      const alarm = page.locator('details', { has: page.locator('summary', { hasText: 'Alarm settings' }) })
      const openAlarm = async () => {
        if (!(await alarm.evaluate(node => node.open))) await alarm.locator('summary').click()
      }
      const saveHours = async (hours) => {
        await openAlarm()
        await alarm.getByLabel('Stale after (hours)').fill(String(hours))
        await alarm.getByRole('button', { name: 'Save alarm settings' }).click()
        await settled(page, page)
        await page.reload()
        await page.getByRole('heading', { name: 'Health', level: 2 }).waitFor()
        await settled(page, page)
        await openAlarm()
        const shown = await alarm.getByLabel('Stale after (hours)').inputValue()
        if (shown !== String(hours)) fail(`the alarm settings show ${shown} hours after saving ${hours}`)
      }
      await saveHours(6)
      await saveHours(24)

      // Drive both hook executables on a fresh, isolated host profile. Keep the
      // agent credential in the fixture process, outside page JavaScript.
      const home = mkdtempSync(join(tmpdir(), 'memory-briefing-'))
      let appearances = 0
      try {
        const cwd = join(home, 'journey-alpha')
        const config = join(home, 'host.json')
        const env = { HOME: home, PATH: process.env.PATH, TRICKTIC_MEMORY_HOST_CONFIG: config, PYTHONDONTWRITEBYTECODE: '1' }
        execFileSync('git', ['init', '-q', cwd], { env })
        writeFileSync(config, JSON.stringify({ version: 1, url: service.api, token: service.host_token, expires_at: Date.now() / 1000 + 600 }), { mode: 0o600 })
        for (const hook of ['memory_session_hook.py', 'codex_session_hook.py']) {
          const input = JSON.stringify({ cwd, session_id: crypto.randomUUID(), hook_event_name: 'UserPromptSubmit',
            prompt: 'Work on board card EX-259: check the staging flag for deploy script migrations and scratch database integration tests.' })
          const stdout = execFileSync('python3', [join(HERE, '../../../clients/agent', hook)], { cwd, env, input, encoding: 'utf8' })
          const text = stdout ? JSON.parse(stdout).hookSpecificOutput.additionalContext : ''
          appearances += text.split('\n').filter(line => /\(mem(?:cand)?_[A-Za-z0-9_:.-]+\)$/.test(line)).length
        }
      } finally {
        rmSync(home, { recursive: true, force: true })
      }

      // Quality: the scoreboard answers for user traffic only, never with an invented rate.
      const board = await api('scoreboard?window_days=30&bucket=day')
      if (board.status !== 200) fail(`the scoreboard answered ${board.status}`)
      const briefing = board.body.automatic_briefing
      if (appearances === 0 || briefing?.confirmed !== 4 || briefing.shown !== appearances || briefing.unknown_receipts !== 0)
        fail(`hook and scoreboard counts differ (confirmed ${briefing?.confirmed}, shown ${briefing?.shown}, hook rows ${appearances})`)
      if (briefing.passed || briefing.failed || briefing.helpful || briefing.checker_enabled) fail('missing evidence became a rating or outcome')
      await visit(page, page, named('Quality'), 'standalone')
      const final = page.getByRole('region', { name: 'Automatic briefings' })
      await see(final, `${briefing.selected} selected · ${appearances} shown · ${briefing.omitted} omitted · 0 unknown`)
      await see(final, 'Automatic usefulness checks are off')
      await see(final, `0 helpful · 0 mixed · 0 unhelpful · ${appearances} unrated`)
      await see(final, `0 passed · 0 failed · ${briefing.briefings} unknown`)
      const population = board.body.population
      if (population?.purpose !== 'user' || !['probe', 'internal', 'setup', 'replay'].every(kind => population.excluded.includes(kind))) fail('the scoreboard does not attest its user population')
      if (board.body.window?.window_days !== 30 || typeof board.body.window.generated_at !== 'string') fail('the scoreboard window is not reported')
      if (board.body.usefulness.injections < delivered.length) fail('the scoreboard misses the agent\'s delivery')
      if (board.body.usefulness.decided_injections === 0 && board.body.usefulness.usefulness_rate !== null) fail('the scoreboard invented a usefulness rate')

      // Ask memory, Deliveries: the traces list the delivered memory and its write decisions.
      await visit(page, page, named('Ask memory'), 'standalone')
      await page.getByRole('tab', { name: 'Deliveries' }).click()
      const traces = page.getByRole('region', { name: 'Memory traces' })
      await traces.locator(`[data-memory-id="${delivered[0].memory_item_id}"]`).first().waitFor({ timeout: 30_000 })
      await traces.getByRole('button', { name: 'Show write decisions' }).click()
      await settled(page, page)
      if (await traces.locator('.memory-error').count()) fail('the write decision traces show a failure')
      stopIfBroken()
    })

    /** A page-side call to the memory screens' API, as the screens make it. */
    const api = (path, method = 'GET', body) => page.evaluate(async ([path, method, body, binding]) => {
      const caps = await (await fetch('api/memory/v1/controls/capabilities', { headers: { 'X-Memory-Binding': binding } })).json()
      const headers = { 'X-Memory-Binding': binding, 'X-Memory-Contract': 'ade.memory.facade.v1' }
      if (method !== 'GET') Object.assign(headers, {
        'Content-Type': 'application/json', 'Idempotency-Key': crypto.randomUUID(), 'X-Memory-Policy-Epochs': JSON.stringify(caps.fence.policy_epochs),
      })
      const response = await fetch(`api/memory/v1${path}`, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) })
      return { status: response.status, body: await response.json().catch(() => null) }
    }, [path, method, body, alpha])

    await step('Capture & privacy reads the project policy and the owner sets it to Recall only and back', async () => {
      const form = page.locator('form').filter({ has: page.getByRole('heading', { name: 'project policy' }) })
      for (const [value, name] of [['read_only', 'Read only'], ['learn', 'Learn']]) {
        // A saved policy moves the fence, so the owner reloads the screen to act on the new one.
        if (value === 'learn') await page.reload()
        await visit(page, page, SCREENS.find(screen => screen.link === 'Capture & privacy'), 'standalone')
        await form.getByText(`Saved request: ${value === 'learn' ? 'Read only' : 'Learn'}`).waitFor()
        await form.getByRole('group', { name: 'Requested mode' }).locator('label', { has: page.locator(`input[value="${value}"]`) }).click()
        await form.getByRole('button', { name: 'Save policy' }).click()
        await form.getByText(`Server enforced: ${name} · application: enforced`).waitFor()
        const policy = await api('/controls/policy?level=project')
        if (policy.status !== 200 || policy.body.effective.mode !== value || policy.body.application !== 'enforced')
          fail(`the service holds ${JSON.stringify(policy.body?.effective)} after the owner chose ${name}`)
      }
      const caps = await api('/controls/capabilities')
      if (caps.body.coverage_complete !== true) fail(`coverage is not complete with one working computer: ${caps.body.state}`)
      stopIfBroken()
    })

    await step('Connected agents lists the computer, and a new one connects only once the owner approves it', async () => {
      await visit(page, page, SCREENS.find(screen => screen.link === 'Connected agents'), 'standalone')
      const listed = await page.getByLabel('Agent host').locator('option:not([value=""])').allInnerTexts()
      if (listed.length !== 1) fail(`Connected agents lists ${listed.length} computers, not the fixture's one`)
      const line = await api('/hosts/connect', 'POST', {})
      if (line.status !== 200 || !line.body.approval_required) fail(`connect answered ${line.status}`)
      const code = / --code ([A-Z0-9-]+)$/.exec(line.body.command)?.[1] ?? fail('the connect line carries no one-time code')
      if (/memhost_|token/i.test(JSON.stringify(line.body))) fail('the connect line shows a credential')
      // What the installer does with the line, without installing anything here.
      const issued = await (await fetch(`${service.api}/api/memory/v1/host/install-code`, {
        method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ code }),
      })).json()
      if (issued.approval !== 'pending') fail('a computer from Connected agents did not wait for approval')
      const asAgent = () => fetch(`${service.api}/api/memory/v1/binding`, {
        headers: { authorization: `Bearer ${issued.token}`, 'x-memory-scope': 'project:journey-alpha' },
      })
      if ((await asAgent()).status !== 403) fail('an unapproved computer was let in')
      await fetch(`${service.api}/api/memory/v1/host/install-report`, {
        method: 'POST', headers: { authorization: `Bearer ${issued.token}`, 'content-type': 'application/json' },
        body: JSON.stringify({ overall_state: 'healthy', components: { claude: 'healthy' }, hostname: 'journey-laptop', client_version: 'journey' }),
      })
      const hosts = await api('/hosts?limit=50')
      const waiting = hosts.body.items.find(item => item.host.hostname === 'journey-laptop') ?? fail('the new computer is not listed')
      if (waiting.state !== 'awaiting_approval') fail(`the new computer is ${waiting.state}`)
      const approved = await api(`/hosts/${waiting.host.id}/approve`, 'POST', {})
      if (approved.status !== 200) fail(`approving answered ${approved.status}`)
      if ((await asAgent()).status !== 200) fail('the approved computer is still refused')
      await page.reload()
      await page.getByRole('heading', { name: 'Connected agents', level: 2 }).waitFor()
      await settled(page, page)
      const after = await page.getByLabel('Agent host').locator('option:not([value=""])').allInnerTexts()
      if (!after.includes('journey-laptop')) fail(`the approved computer is not in the list: ${after.join(', ')}`)
      // Leave the fixture as it was for the embedded part.
      if ((await api(`/hosts/${waiting.host.id}/disconnect`, 'POST', {})).status !== 200) fail('disconnecting answered an error')
      stopIfBroken()
    })

    await step('the Library uses one of the project\'s memories in every project', async () => {
      await visit(page, page, SCREENS[1], 'standalone')
      await page.locator('[data-memory-id]').first().click()
      await page.waitForFunction(() => /[?&]item=/.test(window.location.hash))
      await settled(page, page)
      const scope = page.getByRole('region', { name: 'Scope promotion' })
      await scope.getByLabel('Target scope type').selectOption('global_user')
      await scope.getByLabel('Target scope ID').fill(ownerId)
      await scope.getByRole('button', { name: 'Preview broader applicability' }).click()
      await scope.getByText('Scope broadening preview').waitFor()
      await scope.getByText(/Agents in every project will be able to recall this memory/).waitFor()
      const content = await page.locator('main').innerText()
      await scope.getByRole('button', { name: 'Confirm scope broadening' }).click()
      await page.waitForFunction(async ([binding]) => {
        const reply = await fetch('api/memory/v1/items?limit=50', { headers: { 'X-Memory-Binding': binding } })
        const page = await reply.json()
        return page.items?.some(item => item.scope.type === 'global_user' && item.predecessor_id)
      }, [own], { timeout: 30_000 }).catch(() => fail('the memory did not arrive in the owner\'s own memory'))
      if (!/staging flag|scratch database/.test(content)) fail('the promoted memory is not one the agent saved')
      await page.getByRole('button', { name: 'Back to previous view' }).click()
      await page.getByRole('heading', { name: 'Library', level: 2 }).waitFor()
    })

    await step('a link to a screen survives a reload, and Back returns to the screen before', async () => {
      await page.getByRole('link', { name: 'Health', exact: true }).click()
      await page.getByRole('heading', { name: 'Health', level: 2 }).waitFor()
      await page.getByRole('link', { name: 'Ask memory', exact: true }).click()
      await page.getByRole('heading', { name: 'Ask memory', level: 2 }).waitFor()
      await page.reload()
      await page.getByRole('heading', { name: 'Ask memory', level: 2 }).waitFor()
      if (await page.getByLabel('Project').inputValue() !== alpha) fail('the reload lost the project')
      await page.goBack()
      await page.getByRole('heading', { name: 'Health', level: 2 }).waitFor()
    })

    await step('the two ADE screens the settings pages replaced lead to those pages', async () => {
      await page.getByRole('link', { name: 'Home', exact: true }).click()
      await page.getByRole('link', { name: 'Open Models' }).or(page.getByRole('link', { name: /Get started/ })).first().click()
      await page.getByRole('heading', { name: 'Models', level: 2, exact: true }).waitFor()
      // Models with its status header; what it says is the settings journey's business.
      await page.locator('.st-status').first().waitFor()
      // The old models overview address lands there too.
      await page.goto(`${base}#/overview`)
      await page.waitForFunction(() => window.location.hash === '#/models')
      // The moved module no longer has a Models or Setup screen of its own.
      for (const gone of ['setup', 'settings']) {
        await page.goto(`${base}#/memory/${gone}`)
        await page.getByRole('heading', { name: 'Home', level: 2 }).waitFor()
      }
    })

    await step('every memory screen fits a phone with no sideways scrolling', async () => {
      await page.setViewportSize({ width: 390, height: 780 })
      for (const screen of SCREENS) {
        await open(page, screen)
        await page.waitForLoadState('networkidle')
        const overflow = await page.evaluate(() => document.scrollingElement.scrollWidth - window.innerWidth)
        if (overflow > 1) fail(`${screen.name ?? screen.link} is ${overflow}px wider than the phone`)
      }
      await shoot(page, 'memory-phone-storage', { fullPage: true })
      await page.setViewportSize({ width: 1280, height: 900 })
    })

    await step('the memory screens\' API answers the signed-in owner and no one else', async () => {
      // Use the browser context's cookies, with an explicit request deadline.
      // page.evaluate(fetch(...)) has no Playwright action timeout: a stalled
      // request used to hide this assertion until the outer 15-minute deadline.
      // Dispose every status-only response instead of retaining its body/socket.
      const status = async (address, headers = {}) => {
        const response = await context.request.get(address, { headers, timeout: 30_000 })
        try { return response.status() } finally { await response.dispose() }
      }
      const before = await status(`${origin}/api/memory/v1/items`, { 'X-Memory-Binding': alpha })
      if (before !== 200) fail(`the signed-in owner was refused the library (${before})`)
      // A project is named by id, never by a name or a path.
      const unnamed = await status(`${origin}/api/memory/v1/items`)
      if (unnamed !== 400) fail(`a request with no project was answered (${unnamed})`)
      // The agent listener serves none of this to a browser session.
      const agent = await status(`${service.api}/api/memory/v1/bindings`)
      if (agent !== 404 && agent !== 403) fail(`the agent API answered the site's project list (${agent})`)
      // The owner stays signed in for the embedded part: the frame must not use this sign-in.
    })

    // -------------------------------------------------------------- embedded
    servers.push(await standInAde(service, adePort))
    const adePage = watch(await context.newPage(), true)
    const frame = adePage.frameLocator('iframe[title="Memory"]')
    looking = frame
    const heard = type => adePage.evaluate(wanted => window.heard.filter(message => message.type === wanted), type)
    const hears = (type, test, why) => adePage.waitForFunction(
      ([wanted, source]) => window.heard.some(message => message.type === wanted && new Function('message', `return ${source}`)(message)),
      [type, test], { timeout: 30_000 }).catch(() => fail(`the ADE page never heard ${type}: ${why}`))

    await step('the ADE page frames the site and signs it in with a one-time ticket, with its theme, project and page', async () => {
      await adePage.goto(`${ade}/?theme=light&project=${alpha}&page=memory/library`)
      await frame.getByRole('heading', { name: 'Library', level: 2 }).waitFor({ timeout: 30_000 })
      await hears('signed-in', 'message.expires_at * 1000 > Date.now()', 'the ticket was not accepted')
      // A child locator can appear visible while the outer iframe is hidden.
      await adePage.locator('iframe[title="Memory"]').waitFor({ state: 'visible' })
      await frame.locator('a[aria-current="page"]:focus').waitFor()
      const focused = await frame.locator(':focus').getAttribute('aria-current')
      if (focused !== 'page') fail('the signed-in frame did not focus its current menu entry')
      // No click is needed to dismiss or start using the framed pages.
      await adePage.keyboard.press('Escape')
      await hears('close', 'true', 'Escape immediately after sign-in')
      if ((await heard('close')).length !== 1) fail('the initial Escape posted close more than once')
      await adePage.keyboard.press('Tab')
      if (await frame.locator(':focus').count() !== 1) fail('Tab left the signed-in frame')

      if (await adePage.evaluate(() => window.tickets) !== 1) fail('the ADE bought more than one ticket to sign in')
      const first = (await heard('ready'))[0]
      if (!first || !first.versions.includes(1)) fail('the frame did not announce the contract version')
      // Theme and project came from the ADE; the owner's own choice in this browser is dark.
      const kind = await frame.locator('html').getAttribute('data-theme-kind')
      if (kind !== 'light') fail(`the frame is ${kind}, not the ADE's light theme`)
      if (await frame.getByLabel('Project').inputValue() !== alpha) fail('the frame did not open the ADE\'s project')
      await hears('navigated', `message.location.page === 'memory/library' && message.location.project === '${alpha}' && message.title === 'Library'`, 'where the owner is')
      // Signed in by the ADE: no password page, no sign-out, no theme switch of its own.
      for (const absent of [frame.getByLabel('Password'), frame.getByRole('button', { name: 'Sign out' }), frame.getByRole('radiogroup', { name: 'Theme' })]) {
        if (await absent.count()) fail('the framed pages show a control that belongs to the standalone site')
      }
      await settled(frame, adePage)
      await shoot(adePage, 'memory-embedded-library')
    })

    await step('every memory screen opens inside the ADE window and reports where the owner went', async () => {
      for (const screen of SCREENS) {
        await visit(frame, adePage, screen, 'embedded')
        await hears('navigated', `message.location.page === '${screen.page}' && message.title === '${screen.link}'${screen.record ? ` && message.location.record === '${screen.record}'` : ''}`, screen.name ?? screen.link)
      }
      stopIfBroken()
      for (const screen of SCREENS) {
        const name = screen.name ?? screen.link
        if (seen.embedded[name] !== seen.standalone[name]) fail(`${name} ${seen.embedded[name]} inside the ADE but ${seen.standalone[name]} at the site`)
      }
    })

    await step('the ADE changes the theme, the project and the page from outside', async () => {
      await adePage.evaluate(() => window.tell({ type: 'theme', theme: 'dark' }))
      await frame.locator('html[data-theme-kind="dark"]').waitFor()
      await adePage.evaluate(() => window.tell({ type: 'navigate', location: { page: 'memory/health', record: 'quality' } }))
      await frame.getByRole('link', { name: 'Quality', exact: true }).and(frame.locator('[aria-current="page"]')).waitFor()
      await adePage.evaluate(id => window.tell({ type: 'project', project: id }), own)
      await frame.locator(`select >> nth=0`).waitFor()
      await adePage.waitForFunction(id => window.heard.some(message => message.type === 'navigated' && message.location.project === id), own)
      if (await frame.getByLabel('Project').inputValue() !== own) fail('the frame did not follow the ADE to another project')
      await adePage.evaluate(() => window.tell({ type: 'navigate', location: { page: 'memory/nowhere' } }))
      await hears('error', "message.code === 'unknown_page'", 'an unknown page')
    })

    await step('Escape closes details first, then posts close once from the background or a control', async () => {
      await adePage.evaluate(id => window.tell({ type: 'project', project: id }), alpha)
      await frame.getByRole('link', { name: 'Library', exact: true }).click()
      await frame.getByRole('heading', { name: 'Library', level: 2 }).waitFor()
      await settled(frame, adePage)
      const inFrame = adePage.frames().find(candidate => candidate.url().startsWith(`${origin}/embed/`))
      if (await frame.getByLabel('Project').inputValue() !== alpha) fail('the Escape check did not return to the project with saved memories')
      const background = async () => {
        await inFrame.evaluate(() => {
          document.activeElement?.blur()
          document.body.focus()
        })
        if (!await inFrame.evaluate(() => document.activeElement === document.body)) fail('background focus is not on the document body')
      }
      const closes = async (change, label) => {
        const before = (await heard('close')).length
        await adePage.keyboard.press('Escape')
        // postMessage is asynchronous: wait for delivery, then check no duplicate.
        if (change) await adePage.waitForFunction(count => window.heard.filter(message => message.type === 'close').length > count, before)
        await adePage.waitForTimeout(150)
        if ((await heard('close')).length !== before + change) fail(`${label}: Escape did not post close ${change} times`)
      }
      await frame.locator('.st-nav-head h1').click()
      if (!await inFrame.evaluate(() => document.activeElement === document.body)) fail('clicking the page background did not focus the body')
      await closes(1, 'clicked page background')
      await background()
      await closes(1, 'Library document body')
      await frame.getByLabel('Project').focus()
      await closes(1, 'Project control')
      await frame.locator('[data-memory-id]').first().click()
      await inFrame.waitForFunction(() => /[?&]item=/.test(window.location.hash))
      await settled(frame, adePage)
      await background()
      await closes(0, 'open memory on background')
      await inFrame.waitForFunction(() => !/[?&]item=/.test(window.location.hash))
      await frame.getByRole('heading', { name: 'Library', level: 2 }).waitFor()
      await frame.locator('[data-memory-id]').first().click()
      await inFrame.waitForFunction(() => /[?&]item=/.test(window.location.hash))
      await frame.getByLabel('Project').focus()
      await closes(0, 'open memory on control')
      await inFrame.waitForFunction(() => !/[?&]item=/.test(window.location.hash))
      // A search input consumes its first Escape to clear, before any close.
      const search = frame.getByRole('searchbox').first()
      await search.fill('a search to clear')
      await closes(0, 'handled search input')
      if (await search.inputValue()) fail('Escape did not clear the search input')
      await closes(1, 'empty search input')
      // Settings screens share the same document fallback as memory screens.
      for (const name of ['Models', 'Accounts', 'Usage', 'History']) {
        await frame.getByRole('link', { name, exact: true }).click()
        await settled(frame, adePage)
        await background()
        await closes(1, `${name} background`)
        await frame.getByRole('link', { name, exact: true }).focus()
        await closes(1, `${name} menu control`)
      }
    })

    await step('the frame has the ADE\'s standing and its own sign-in, not the owner\'s', async () => {
      const inFrame = adePage.frames().find(candidate => candidate.url().startsWith(`${origin}/embed/`)) ?? fail('the frame is not at /embed/')
      const status = (path, init) => inFrame.evaluate(([address, options]) => fetch(address, options).then(response => response.status), [path, init])
      if (await status('api/settings/v1/session') !== 200) fail('the frame cannot read its own session')
      const session = await inFrame.evaluate(() => fetch('api/settings/v1/session').then(response => response.json()))
      if (!session.signed_in || !session.embedded) fail('the frame is not on an embedded session')
      // Passwords belong to the owner's own sign-in.
      for (const path of ['api/settings/v1/account', 'api/settings/v1/password']) {
        const answer = await status(path, path.endsWith('password') ? { method: 'POST', headers: { 'content-type': 'application/json' }, body: '{}' } : undefined)
        if (answer !== 404) fail(`the frame reached ${path} (${answer})`)
      }
      // No script in the frame can read either sign-in.
      const cookies = await inFrame.evaluate(() => document.cookie)
      if (cookies) fail('a script in the frame can read a cookie')
      const stored = await context.cookies(`${origin}/embed/`)
      // The frame's cookie is not sent anywhere outside /embed/.
      if ((await context.cookies(`${origin}/api/memory/v1/bindings`)).some(cookie => cookie.name === 'tm-embed')) fail('the frame\'s session cookie reaches the owner\'s own routes')
      const embed = stored.find(cookie => cookie.name === 'tm-embed') ?? fail('the frame has no session cookie')
      if (!embed.httpOnly || embed.path !== '/embed/' || embed.sameSite !== 'Strict') fail('the frame\'s session cookie is not confined to /embed/')
      if (embed.expires - Date.now() / 1000 > 16 * 60) fail('the frame\'s session lasts longer than a quarter of an hour')
      // The owner's own site refuses every frame, even from the allowed ADE page.
      const own = await context.newPage()
      await own.goto(`${ade}/?path=/`)
      await own.waitForTimeout(1500)
      const blocked = own.frames().filter(candidate => candidate !== own.mainFrame())
      if (blocked.some(candidate => candidate.url().startsWith(origin))) fail('the owner\'s own site was shown in a frame')
      await own.close()
    })

    await step('a page on another address cannot frame the pages or spend a ticket', async () => {
      const other = await new Promise((done, refuse) => {
        const server = createServer((request, response) => {
          response.writeHead(200, { 'content-type': 'text/html; charset=utf-8' })
          response.end(`<!doctype html><title>Elsewhere</title><iframe title="Memory" src="${origin}/embed/"></iframe>`)
        })
        server.once('error', refuse)
        server.listen(0, '127.0.0.1', () => done(server))
      })
      servers.push(other)
      const elsewhere = await context.newPage()
      await elsewhere.goto(`http://127.0.0.1:${other.address().port}/`)
      await elsewhere.waitForTimeout(1500)
      if (elsewhere.frames().some(candidate => candidate !== elsewhere.mainFrame() && candidate.url().startsWith(origin))) fail('another address framed the memory pages')
      await elsewhere.close()
      // A ticket bought for another address is refused by the service outright.
      const bought = await fetch(`${service.api}/api/v1/memory/ade/embed-ticket`, {
        method: 'POST', headers: { authorization: `Bearer ${service.ade_token}`, 'content-type': 'application/json' },
        body: JSON.stringify({ contract_version: 'tricktic.memory.embed.v1', origin: `http://127.0.0.1:${other.address().port}` }),
      }).then(response => response.json())
      const inFrame = adePage.frames().find(candidate => candidate.url().startsWith(`${origin}/embed/`))
      const spent = await inFrame.evaluate(([ticket, parent]) => fetch('api/settings/v1/embed/session', {
        method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ ticket, parent_origin: parent }),
      }).then(response => response.status), [bought.ticket, ade])
      if (spent !== 403) fail(`a ticket bought for another address was accepted (${spent})`)
      // Neither the agent credential nor the host credential buys one.
      const host = await fetch(`${service.api}/api/v1/memory/ade/embed-ticket`, {
        method: 'POST', headers: { authorization: `Bearer ${service.host_token}`, 'content-type': 'application/json' },
        body: JSON.stringify({ contract_version: 'tricktic.memory.embed.v1', origin: ade }),
      })
      if (host.status !== 403) fail(`a host credential bought a sign-in ticket (${host.status})`)
    })

    await step('when its session ends the frame asks the ADE for a new ticket and carries on', async () => {
      const inFrame = adePage.frames().find(candidate => candidate.url().startsWith(`${origin}/embed/`))
      const before = await adePage.evaluate(() => window.tickets)
      const ended = await inFrame.evaluate(() => fetch('api/settings/v1/sign-out', { method: 'POST' }).then(response => response.status))
      if (ended !== 204) fail(`the frame could not end its session (${ended})`)
      await frame.getByRole('link', { name: 'Review', exact: true }).click()
      await hears('ticket-needed', "message.reason === 'expired'", 'the session ended')
      await adePage.waitForFunction(count => window.tickets > count, before)
      await frame.getByRole('heading', { name: 'Review', level: 2 }).waitFor({ timeout: 30_000 })
      await adePage.waitForLoadState('networkidle')
      const failures = await frame.locator('.memory-error').allInnerTexts()
      if (failures.length) fail(`after signing in again Review shows a failure: ${failures.join(' | ').slice(0, 200)}`)
      // The owner's own tab was signed in the whole time and still is.
      const owner = await page.evaluate(() => fetch('api/settings/v1/account').then(response => response.status))
      if (owner !== 200) fail(`the owner's own sign-in ended with the frame's (${owner})`)
    })

    await step('the model pages are in the ADE window too, with the ADE\'s standing', async () => {
      await frame.getByRole('link', { name: 'Models', exact: true }).click()
      await frame.getByRole('heading', { name: 'Models', level: 2, exact: true }).waitFor()
      await frame.locator('.st-status').first().waitFor()
      if (await frame.getByRole('alert').count()) fail('Models shows a failure inside the ADE window')
      await hears('navigated', "message.location.page === 'models'", 'the Models page')
      await shoot(adePage, 'memory-embedded-models')
    })

    await step('the owner signs out at the site; the frame was never a way around that', async () => {
      await page.bringToFront()
      await page.goto(`${base}#/memory/overview`)
      await page.getByRole('button', { name: 'Sign out' }).click()
      await see(page, 'You signed out.')
      const status = await page.evaluate(() => fetch('api/memory/v1/bindings').then(response => response.status))
      if (status !== 401) fail(`a signed-out browser reached the memory screens' API (${status})`)
    })

    await context.close()
    if (problems.length) fail(`the browser reported problems:\n  ${[...new Set(problems)].join('\n  ')}`)
    for (const mode of ['standalone', 'embedded']) {
      console.log(`  ${mode}:`)
      for (const screen of SCREENS) console.log(`    ${screen.name ?? screen.link}: ${seen[mode][screen.name ?? screen.link]}`)
    }
    console.log(`Memory journey passed: ${steps.length} steps, ${SCREENS.length} screens in each mode${screenshots ? `; screenshots saved to ${screenshots}` : ''}.`)
  } finally {
    if (option('--report')) writeFileSync(resolve(option('--report')), JSON.stringify(report, null, 1))
    for (const server of servers) server.close()
    await browser.close()
  }
}

main().catch(error => { console.error(`Memory journey failed: ${error.message}`); process.exit(1) })

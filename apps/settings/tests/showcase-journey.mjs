#!/usr/bin/env node
// The public screenshots (scripts/ops/public/screenshots.py): a fresh install
// with invented projects and memories, set up the way an owner would, and its
// pages photographed in light and dark.
//
//   node tests/showcase-journey.mjs --state FILE --screenshots DIR
//
// FILE is what `memory-fixture-settings --showcase` wrote when it started. That
// service lists models without prices, has a month of earlier daily scores, and
// stands in for the entity extractor and the usefulness grader. Here the owner
// connects a key and picks models, agents save memories and recall them in
// sessions, and the owner proposes two facts for review. Every word on the
// pictures is invented. `scripts/dev/settings_journey.py --showcase` runs this.
import { existsSync, mkdirSync, readFileSync, readdirSync } from 'node:fs'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'
import { chromium } from 'playwright-core'
import { savePageText } from './page-text.mjs'

const args = process.argv.slice(2)
const option = name => { const at = args.indexOf(name); return at >= 0 ? args[at + 1] : undefined }
const PASSWORD = 'a long enough password'
const KEY = 'sk-or-showcase-0123456789abcdef'
/** Agent sessions per scope: enough graded recalls for every score (the Helping score needs 100 a week). */
const SESSIONS = 50

/** What agents saved, by scope: a title, the memory and its tags. */
const MEMORIES = {
  'project:checkout-service': [
    ['Payment retries', 'The Payment gateway client retries a declined charge at most twice, two seconds apart. Never retry after a Fraud check decline.', ['payments']],
    ['Migrations run before the release', 'Database migrations run in the Deploy pipeline before the new release starts. Roll back with the matching down script.', ['deploy']],
    ['Tests never touch staging', 'Integration tests use a throwaway PostgreSQL container, never the shared Staging database.', ['testing']],
    ['Order totals are whole cents', 'The Order service stores totals as whole cents in integers. Never use floating point for amounts.', ['orders']],
    ['New checkout steps ship dark', 'New Checkout flow steps ship behind Feature flags in config/flags.yaml and are turned on one region at a time.', ['release']],
    ['Verify webhook signatures', 'Verify every Payment gateway Webhooks signature before reading the body, and reject anything older than five minutes.', ['payments', 'security']],
    ['Cart cache lifetime', 'The Cart cache in Redis expires after 30 minutes. Clear it with the cart:flush task after a schema change.', ['performance']],
    ['Formatting before commit', 'Run make fmt before committing. CI rejects code that is not formatted.', ['style']],
  ],
  'project:mobile-app': [
    ['Release builds are signed in CI', 'Release builds are signed in CI. Signing keys never go into the repository.', ['release']],
    ['Regenerate the API client', 'The app reaches checkout-service through the generated API client in src/api. Regenerate it after the OpenAPI spec changes.', ['api']],
    ['Offline orders', 'Offline mode keeps orders in a local Order queue and sends them when the connection returns. The queue holds at most 50 orders.', ['offline']],
    ['Screenshot tests on two phones', 'Screenshot tests run on a small and a large phone. Update the reference images with npm run snapshots.', ['testing']],
    ['Every button has a label', 'Accessibility: every button needs a label. The Linter fails the build without one.', ['accessibility']],
  ],
  global_user: [
    ['Plain English in reports', 'Write Pull requests descriptions and reports in plain English, without jargon.', ['writing']],
    ['Small pull requests', 'Keep Pull requests small: one change each, with its tests.', ['workflow']],
    ['Ask before deploying', 'Never deploy to Production without an explicit go from the owner.', ['deploy']],
    ['Explain failures with the output', 'When a check fails, quote the failing output instead of summarising it.', ['writing']],
    ['Prefer the existing tools', 'Use the repository scripts for builds and tests before writing new ones.', ['workflow']],
  ],
}
/** What agents ask in their sessions, by scope. */
const QUESTIONS = {
  'project:checkout-service': ['payment retries declined charge', 'deploy migrations release', 'integration tests database', 'order totals cents', 'checkout feature flags', 'webhook signatures', 'cart cache redis', 'formatting CI'],
  'project:mobile-app': ['release builds signing', 'API client regenerate', 'offline orders queue', 'screenshot tests phones', 'button accessibility label'],
  global_user: ['plain English reports', 'pull requests small', 'deploy production', 'failing output', 'repository scripts'],
}
/** What the owner proposes and leaves for review. */
const PROPOSALS = [
  ['Tax moves to its own service', 'From next sprint, tax is calculated by tax-service. The tax table inside checkout-service is being retired.', 'Team planning notes, 14 October.'],
  ['Staging resets on Mondays', 'The Staging database is reset every Monday at 06:00 UTC. Anything stored there is lost.', 'Operations calendar.'],
]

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

async function main() {
  const statePath = option('--state') ?? fail('usage: node tests/showcase-journey.mjs --state FILE --screenshots DIR')
  const folder = resolve(option('--screenshots') ?? fail('--screenshots is required'))
  const service = JSON.parse(readFileSync(statePath, 'utf8'))
  const base = service.site
  const browser = await chromium.launch({ executablePath: findChromium(), args: ['--no-sandbox', '--disable-dev-shm-usage'] })
  const problems = []
  const host = (scope, extra = {}) => ({
    authorization: `Bearer ${service.host_token}`, 'content-type': 'application/json', 'x-memory-scope': scope,
    'x-memory-contract': 'ade.memory.facade.v1', ...extra,
  })
  const step = async (name, run) => {
    const started = Date.now()
    try { await run() } catch (error) { error.message = `${name}: ${error.message}`; throw error }
    console.log(`  ok  ${name} (${Date.now() - started} ms)`)
  }

  try {
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, colorScheme: 'light', deviceScaleFactor: 1 })
    const page = await context.newPage()
    page.on('pageerror', error => problems.push(`page error: ${error.message}`))
    page.on('response', response => { if (response.status() >= 500) problems.push(`the service failed: ${response.status()} ${response.url()}`) })
    const see = (scope, text) => scope.getByText(text).first().waitFor({ state: 'visible', timeout: 60_000 })
    const card = id => page.getByTestId(id)
    const button = (scope, name) => scope.getByRole('button', { name, exact: true })
    const go = async (name, heading = name) => {
      await page.getByRole('link', { name, exact: true }).click()
      await page.getByRole('heading', { name: heading, level: 2 }).first().waitFor()
    }
    /** Quiet twice and nothing still loading. */
    const settled = async () => {
      for (let turn = 0; turn < 40; turn += 1) {
        await page.waitForLoadState('networkidle')
        await page.waitForTimeout(350)
        if (!/\b(Loading|Checking)\b[^.\n]*…/.test(await page.locator('main').innerText())) return
      }
      fail('a page never finished loading')
    }
    /** The page in both themes, with the text it shows beside each picture. */
    const shoot = async (name, options = {}) => {
      mkdirSync(folder, { recursive: true })
      for (const scheme of ['light', 'dark']) {
        await page.emulateMedia({ colorScheme: scheme })
        await page.waitForTimeout(200)
        // Named apart from the other journeys' pictures, which share the folder.
        const path = join(folder, `showcase-${name}-${scheme}.png`)
        await page.screenshot({ path, ...options })
        await savePageText(page, path)
      }
      await page.emulateMedia({ colorScheme: 'light' })
    }
    const apply = async (role, model) => {
      const scope = card(`role-${role}`)
      await scope.getByLabel('Account').selectOption({ label: 'OpenRouter' })
      await scope.getByLabel('Model').selectOption({ label: model })
      await button(scope, 'Test').click()
      await see(scope, 'Apply turns it on for every project.')
      await button(scope, 'Apply to every project').click()
      await card(`projects-${role}`).filter({ hasText: 'All 3 projects use it.' }).waitFor({ timeout: 60_000 })
    }

    await step('the owner sets a password, connects a key and picks a model for each role', async () => {
      await page.goto(base)
      await page.getByLabel('Setup code').fill(service.setup_code)
      await page.getByLabel('New password', { exact: true }).fill(PASSWORD)
      await page.getByLabel('New password again').fill(PASSWORD)
      await page.getByRole('button', { name: 'Set password and open settings' }).click()
      await see(page, 'Memory has no models yet')
      await go('Accounts')
      await card('account-openrouter').getByLabel('OpenRouter key').fill(KEY)
      await button(card('account-openrouter'), 'Connect').click()
      await see(card('account-openrouter'), 'Not checked yet')
      await go('Models')
      for (const [role, model] of [['search', 'Voyage 4 Large'], ['ranking', 'voyageai/rerank-3'], ['writer', 'Fixture Writer Small'], ['judge', 'Fixture Judge Large']]) {
        await apply(role, model)
      }
    })

    await step('agents save memories in two projects and in the owner\'s own memory', async () => {
      for (const [scope, memories] of Object.entries(MEMORIES)) {
        for (const [index, [title, content, tags]] of memories.entries()) {
          const response = await fetch(`${service.api}/api/memory/v1/host/write`, {
            method: 'POST', headers: host(scope, { 'idempotency-key': `showcase-${scope}-${index}` }),
            body: JSON.stringify({ tool: 'remember', agent: index % 3 === 1 ? 'codex' : 'claude', arguments: { title, content, kind: 'semantic', confidence: 'likely', tags } }),
          })
          if (response.status !== 200) fail(`a save in ${scope} was refused (${response.status}): ${(await response.text()).slice(0, 200)}`)
        }
      }
    })

    await step('agent sessions recall memories, automatically and on purpose', async () => {
      const recall = async (scope, session, query, automatic) => {
        for (let attempt = 1; ; attempt += 1) {
          const response = await fetch(`${service.api}/api/memory/v1/mcp`, {
            method: 'POST', headers: host(scope, { 'x-memory-session-agent': 'claude', 'x-memory-session-id': session }),
            body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'recall', arguments: { query, automatic, budget: { max_items: 4 } } } }),
          })
          const body = await response.text()
          if (response.status === 200 && !body.includes('"isError":true') && !body.includes('"error":')) return
          // Memory changed under the recall (the stand-in extractor is linking new memories): ask again.
          if (attempt < 8 && body.includes('revision_conflict')) { await new Promise(done => setTimeout(done, 250 * attempt)); continue }
          fail(`a recall in ${scope} failed (${response.status}): ${body.slice(0, 300)}`)
        }
      }
      const work = []
      for (const [scope, questions] of Object.entries(QUESTIONS)) {
        for (let n = 0; n < SESSIONS; n += 1) {
          const session = `showcase-${scope.replace(/\W+/g, '-')}-${n}`
          work.push(async () => {
            // Each session words its questions its own way, as real prompts differ.
            await recall(scope, session, `${questions[n % questions.length]} ${n}`, true)
            await recall(scope, session, `${questions[(n + 2) % questions.length]} again ${n}`, false)
          })
        }
      }
      // A few sessions at a time, as several agents would.
      for (let at = 0; at < work.length; at += 6) await Promise.all(work.slice(at, at + 6).map(run => run()))
    })

    await step('the owner opens the checkout project and proposes two facts for review', async () => {
      await page.goto(`${base}#/memory/library`)
      await page.getByRole('heading', { name: 'Library', level: 2 }).waitFor()
      await page.getByLabel('Project').selectOption({ label: 'checkout-service' })
      await page.waitForFunction(() => /[?&]binding=/.test(window.location.hash))
      const binding = await page.evaluate(() => new URLSearchParams(window.location.hash.split('?')[1]).get('binding'))
      const replies = await page.evaluate(async ([id, proposals]) => {
        const headers = { 'X-Memory-Contract': 'ade.memory.facade.v1', 'X-Memory-Binding': id }
        const caps = await (await fetch('api/memory/v1/controls/capabilities', { headers })).json()
        const statuses = []
        for (const [title, content, note] of proposals) {
          const reply = await fetch('api/memory/v1/candidates', {
            method: 'POST',
            headers: { ...headers, 'Content-Type': 'application/json', 'Idempotency-Key': crypto.randomUUID(), 'X-Memory-Policy-Epochs': JSON.stringify(caps.fence.policy_epochs) },
            body: JSON.stringify({
              scope: { type: caps.scope.scope_type, id: caps.scope.upstream_project_id }, title, content, kind: 'note', confidence: 'uncertain', sensitivity: 'normal',
              sources: [{ type: 'manual', id: crypto.randomUUID(), evidence_note: note, metadata: {} }],
              metadata: { owner_review_required: true },
            }),
          })
          statuses.push(`${reply.status} ${reply.status >= 300 ? (await reply.text()).slice(0, 200) : ''}`)
        }
        return statuses
      }, [binding, PROPOSALS])
      if (replies.some(reply => !reply.startsWith('2'))) fail(`a proposal was refused: ${replies.join(' | ')}`)
      return binding
    })

    await step('the stand-in grader has graded the recalls and every score is filled', async () => {
      const deadline = Date.now() + 120_000
      for (;;) {
        const report = await page.evaluate(async () => {
          const id = new URLSearchParams(window.location.hash.split('?')[1]).get('binding')
          const reply = await fetch('api/memory/v1/scorecard/report', { headers: { 'X-Memory-Contract': 'ade.memory.facade.v1', 'X-Memory-Binding': id } })
          return reply.ok ? reply.json() : null
        })
        const overall = report?.data?.summary?.scores?.overall?.value ?? report?.summary?.scores?.overall?.value
        if (typeof overall === 'number') break
        if (Date.now() > deadline) {
          const each = (report?.projects ?? []).map(p => `${p.project}: ${JSON.stringify(Object.fromEntries(Object.entries(p.scores ?? {}).map(([k, v]) => [k, v.value ?? v.reason])))} sessions ${p.session_counts?.total}`)
          fail(`the account score is still not available:\n  ${each.join('\n  ')}`)
        }
        await page.waitForTimeout(1000)
      }
    })

    await step('every page is photographed in light and dark', async () => {
      // The memory pages on the checkout project; the menu keeps the project from page to page.
      await go('Library')
      await page.getByLabel('Project').selectOption({ label: 'checkout-service' })
      await page.waitForFunction(() => /[?&]binding=/.test(window.location.hash))
      const binding = await page.evaluate(() => new URLSearchParams(window.location.hash.split('?')[1]).get('binding'))
      await go('Library')
      await settled()
      await shoot('library')
      await go('Review')
      await settled()
      await shoot('review')
      // The graph lists entities; their relationships appear as each one's neighbours are expanded.
      await go('Graph')
      await settled()
      await page.setViewportSize({ width: 1280, height: 960 })
      for (const name of ['Payment gateway', 'PostgreSQL', 'Deploy pipeline', 'Redis']) {
        await page.locator('svg text').filter({ hasText: new RegExp(`^${name}$`) }).click()
        await button(page, 'Expand neighbors').click()
        await settled()
      }
      await button(page, 'Close entity inspector').click()
      const shown = await page.locator('main').innerText()
      if (/Loaded \d+ entities and 0 stored relationships/.test(shown)) fail('the graph shows no relationships')
      await shoot('graph')
      await page.setViewportSize({ width: 1280, height: 900 })
      if (!(await page.evaluate(() => window.location.hash)).includes(`binding=${binding}`)) fail('the graph lost the project')
      // Quality opens on the A/B test; the picture is of the scorecard below it.
      await go('Quality', 'Memory health')
      await settled()
      await see(page, 'Overall')
      await page.locator('section[aria-label="Memory scorecard"]').evaluate(section => section.scrollIntoView({ block: 'start' }))
      await shoot('quality')
      await go('Models')
      await settled()
      await shoot('models')
    })

    await context.close()
    if (problems.length) fail(`the browser reported problems:\n  ${[...new Set(problems)].join('\n  ')}`)
    console.log(`Showcase journey passed; screenshots saved to ${folder}.`)
  } finally {
    await browser.close()
  }
}

main().catch(error => { console.error(`Showcase journey failed: ${error.message}`); process.exit(1) })

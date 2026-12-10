// Real packaged service and worker in the clean VM, with only the downstream
// Codex executable replaced by a fake provider. Search/Ranking remain skipped.
import { chromium } from 'playwright-core'
import { execFileSync } from 'node:child_process'
import { readFileSync, writeFileSync, appendFileSync, mkdirSync, existsSync, statSync } from 'node:fs'
import { join } from 'node:path'

const work = '/root/memory-rehearsal'
if (!existsSync('/etc/tricktic-memory-disposable-rehearsal')) throw new Error('Disposable guest required')
const phase = process.argv[2] || 'setup'
const base = 'http://127.0.0.1:8192'
const api = 'http://127.0.0.1:8190'
const password = 'Invented rehearsal password 48'
const home = join(work, 'agent-home')
const repo = join(home, 'first-project')
const env = { PATH: '/usr/bin:/bin', HOME: home, LANG: 'C.UTF-8' }
const text = 'MEM48 rehearsal: this project uses a blue ceramic teapot.'
const browser = await chromium.launch({ args: ['--no-sandbox', '--disable-dev-shm-usage'] })
const context = await browser.newContext()
const page = await context.newPage()
const onStep = name => page.getByTestId(`step-${name}`).waitFor({ timeout: 30000 })
const see = (scope, words) => scope.getByText(words).first().waitFor({ timeout: 30000 })
const next = async name => { await page.getByTestId('continue').click(); await onStep(name) }

// Kept in a file: the rehearsal shows the journey's output only when it passes.
const note = line => { console.log(line); appendFileSync(join(work, 'journey.log'), line + '\n') }
// The disposable guest's database holds only this test's invented data.
const snapshot = label => {
  const sql = [
    "SELECT b.scope_type, e.model_allowed, (SELECT string_agg(a.surface || '=' || coalesce(a.active->>'state', '?') || '@' || coalesce(a.default_revision::text, '-'), ' ' ORDER BY a.surface) FROM memory_provider_assignments a WHERE a.binding_id = b.id) AS assignments FROM memory_facade_bindings b LEFT JOIN memory_job_egress e ON e.binding_id = b.id ORDER BY b.scope_type",
    "SELECT surface, revision FROM memory_account_model_defaults ORDER BY surface",
    "SELECT a.pid, a.application_name, a.state, now() - a.xact_start AS age, l.mode, l.granted, left(a.query, 160) FROM pg_locks l JOIN pg_class c ON c.oid = l.relation JOIN pg_stat_activity a ON a.pid = l.pid WHERE c.relname = 'memory_item_store_state' AND a.pid <> pg_backend_pid()",
  ]
  try {
    const out = execFileSync('docker', ['exec', '--user', 'postgres', 'tricktic-memory-release-db', 'psql', '-X', '-U', 'postgres', '-d', 'memory',
      ...sql.flatMap(q => ['-c', q])], { encoding: 'utf8', timeout: 20000 })
    note(`--- ${label} ---\n${out}`)
  } catch (error) { note(`--- ${label}: snapshot failed: ${error.message.slice(0, 200)}`) }
}

function agentRecall() {
  const answer = execFileSync(join(home, '.local/bin/tricktic-mem'), ['recall', 'blue ceramic teapot', '--json'], {
    env, cwd: repo,
    encoding: 'utf8', timeout: 30000,
  })
  if (!answer.includes(text)) throw new Error('The installed agent did not recall the invented memory')
}

try {
  await page.goto(base)
  if (phase === 'setup') {
    const state = JSON.parse(readFileSync(join(work, 'browser-state.json')))
    await page.getByLabel('Setup code').fill(state.setup_code)
    await page.getByLabel('New password', { exact: true }).fill(password)
    await page.getByLabel('New password again').fill(password)
    await page.getByRole('button', { name: 'Set password and continue' }).click()
    await onStep('address')
    await page.locator('[data-step="database"]').click()
    await see(page, 'Memory can reach its database')
    await see(page, 'The database is up to date')
    await next('address')
    await page.getByRole('radio', { name: 'This computer only', exact: true }).click()
    // The address step exposes its apply button only until the local choice is saved.
    const local = page.getByRole('button', { name: 'Use this computer only', exact: true })
    if (await local.count()) await local.click()
    await next('account')
    await page.getByTestId('account-codex-subscription').waitFor()
    if (await page.getByRole('heading', { name: /Claude subscription/ }).count()) throw new Error('Personal-only account offered')
    await page.getByTestId('account-codex-subscription').getByRole('button', { name: 'Sign in', exact: true }).click()
    await page.getByTestId('device-code').waitFor()
    writeFileSync('/var/lib/tricktic-memory/rehearsal-provider/control/approve', '')
    await see(page, 'Signed in. Codex subscription is connected.')
    await page.getByTestId('device-login').waitFor({ state: 'detached' })
    await next('models')
    for (const [role, model] of [['writer', 'GPT-6 Sol'], ['judge', 'GPT-5.5']]) {
      const card = page.getByTestId(`role-${role}`)
      await card.getByLabel('Account').selectOption({ label: 'Codex subscription' })
      await card.getByLabel('Model').selectOption({ label: model })
      await card.getByRole('button', { name: 'Test', exact: true }).click()
      await see(card, 'Apply turns it on for every project.')
      await card.getByRole('button', { name: 'Apply to every project', exact: true }).click()
      await see(card, /Applied\./)
    }
    // The guide offers background work once it sees an applied role and the
    // switch is off. A build that already has it on shows no card; the recall
    // phases below still need the worker's judgement, so an off switch fails there.
    snapshot('Writer and Judge applied')
    const backgroundWork = page.getByTestId('background-work')
    if (await backgroundWork.waitFor({ timeout: 30000 }).then(() => true, () => false)) {
      // The card also unmounts while the guide reloads, so check the service's answer itself.
      const [reply] = await Promise.all([
        page.waitForResponse(r => r.request().method() === 'PUT' && new URL(r.url()).pathname.endsWith('/worker')),
        backgroundWork.getByRole('button', { name: 'Turn on for every project', exact: true }).click(),
      ])
      const body = await reply.json().catch(() => ({}))
      if (reply.status() !== 200 || body.worker?.models !== 'on') {
        throw new Error(`Turning background work on failed: ${reply.status()} ${JSON.stringify(body).slice(0, 300)}`)
      }
      note(`Background work: ${JSON.stringify(body.worker)}`)
    } else {
      note('NOTE: the guide showed no background-work card; background work was already on.')
      snapshot('no background-work card')
    }
    if (!(await page.getByTestId('continue').textContent()).includes('Skip for now')) throw new Error('Models cannot be skipped')
    await next('agent')
    await page.getByRole('button', { name: 'Create the step', exact: true }).click()
    const command = (await page.getByTestId('command').textContent()).trim()
    if (!/^curl -fsS http:\/\/127\.0\.0\.1:8190\/api\/memory\/v1\/host\/install\.py \| python3 - --url http:\/\/127\.0\.0\.1:8190 --code [A-Z2-9-]+$/.test(command)) {
      throw new Error('Unexpected agent install command')
    }
    mkdirSync(join(home, '.claude'), { recursive: true, mode: 0o700 })
    mkdirSync(repo, { recursive: true, mode: 0o700 })
    execFileSync('/usr/bin/git', ['init', '-q', repo], { env })
    execFileSync('/bin/sh', ['-c', command], { env, cwd: repo, timeout: 60000, stdio: 'pipe' })
    await see(page, /Connected and checked: .*Claude Code/)
    const configPath = join(home, '.config/tricktic-memory/host-client.json')
    if ((statSync(configPath).mode & 0o777) !== 0o600) throw new Error('Host credential is not private')
    const installed = JSON.parse(readFileSync(configPath))
    const response = await fetch(`${api}/api/memory/v1/host/write`, {
      method: 'POST', headers: { authorization: `Bearer ${installed.token}`, 'content-type': 'application/json',
        'x-memory-scope': 'project:first-project', 'x-memory-contract': 'ade.memory.facade.v1', 'idempotency-key': 'mem48-first-save' },
      body: JSON.stringify({ tool: 'remember', agent: 'claude', promotion: 'judge', arguments: { content: text, kind: 'semantic' } }),
    })
    if (response.status !== 200) throw new Error(`The installed agent could not save (${response.status})`)
    const saved = (await response.json()).remember
    if (saved?.outcome !== 'queued' || saved.memory_item_id !== null) throw new Error('The save did not require the worker judge')
    await next('ready')
    await see(page, 'You can open Memory now and finish the rest later; this guide stays in the menu as Setup guide.')
    await page.getByTestId('finish').click()
    await page.getByRole('navigation', { name: 'Memory pages' }).waitFor()
    // The actual installed CLI must retrieve the saved content, not just accept a write.
    const deadline = Date.now() + 90000
    for (;;) {
      try { agentRecall(); break } catch (error) {
        if (Date.now() > deadline) { snapshot('recall gave up'); throw error }
        await new Promise(resolve => setTimeout(resolve, 1000))
      }
    }
    console.log('PASS: browser guide, fake account, tested Writer/Judge, background promotion, explicit Search/Ranking skips, installed-agent save and recall.')
  } else {
    await page.getByLabel('Password', { exact: true }).fill(password)
    await page.getByRole('button', { name: 'Sign in', exact: true }).click()
    await page.getByRole('navigation', { name: 'Memory pages' }).waitFor()
    agentRecall()
    console.log('PASS: owner sign-in and installed-agent recall survived the lifecycle check.')
  }
} catch (error) {
  // Screenshots and page text remain private, inside the disposable VM.
  await page.screenshot({ path: join(work, 'failure.png'), fullPage: true }).catch(() => {})
  console.error(`FAIL: browser journey: ${error.message.split('\n')[0].replace(/[A-Z2-9]{5}(?:-[A-Z2-9]{5}){4}/g, '[setup code]')}`)
  process.exitCode = 1
} finally {
  await browser.close()
}

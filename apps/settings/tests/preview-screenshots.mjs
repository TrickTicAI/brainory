// Screenshots of every page of the synthetic preview (preview/README.md).
//   node tests/preview-screenshots.mjs <preview url> <out dir> [--themes dark,light] [--sizes 1440x900,2560x1440] [--offer live|all] [--only name,name] [--jpeg-from WIDTH]
// Shots at least --jpeg-from pixels wide are saved as JPEG (quality 82) to keep large ones small.
// The preview must already be running (`npm run preview:synthetic`).
import { existsSync, mkdirSync, readdirSync } from 'node:fs'
import { homedir } from 'node:os'
import { join } from 'node:path'
import { chromium } from 'playwright-core'

const [base, out = 'preview-shots', ...rest] = process.argv.slice(2)
if (!base) throw new Error('usage: preview-screenshots.mjs <preview url> <out dir> [options]')
const option = (name, fallback) => {
  const at = rest.indexOf(`--${name}`)
  return at >= 0 ? rest[at + 1] : fallback
}
const themes = option('themes', 'dark').split(',')
const sizes = option('sizes', '1440x900').split(',').map((s) => s.split('x').map(Number))
const offer = option('offer', 'live')
const only = option('only', '')?.split(',').filter(Boolean)
const jpegFrom = Number(option('jpeg-from', 'Infinity'))

/** Every page: name, address after `#`, and what to do once it shows. */
export const PAGES = [
  ['sign-in', '/accounts', undefined, 'scenario=signed-out'],
  ['first-password', '/accounts', undefined, 'scenario=first-run'],
  ['setup-guide', '/setup', undefined, 'scenario=new-install'],
  ['setup-guide-steps', '/setup', async (page) => {
    await page.getByLabel('Setup code').fill('ABCDE-FGHJK-LMNPQ-RSTUV-WXYZ2')
    await page.getByLabel('New password', { exact: true }).fill('a synthetic password')
    await page.getByLabel('New password again').fill('a synthetic password')
    await page.getByRole('button', { name: /Set password/ }).click()
    await page.waitForTimeout(1200)
  }, 'scenario=new-install'],
  ['accounts', '/accounts'],
  ['claude-signin', '/accounts', async (page) => {
    await page.getByTestId('account-claude-subscription').getByRole('button', { name: /Sign in/ }).click()
    await page.getByTestId('device-link').waitFor()
    const popup = page.context().waitForEvent('page')
    await page.getByTestId('device-link').click()
    await (await popup).close()
    await page.getByLabel(/Paste the code/).fill('kQ7x-synthetic-code')
    await page.waitForTimeout(600)
  }],
  ['codex-signin', '/accounts', async (page) => {
    const codex = page.getByTestId('account-codex-subscription')
    await codex.getByRole('button', { name: /Sign in/ }).click()
    await page.getByTestId('device-code').waitFor()
    await page.waitForTimeout(600)
  }, 'scenario=every-account'], ['models', '/models'], ['usage', '/usage'], ['history', '/history'],
  ['home', '/memory/overview'], ['memory-library', '/memory/library'], ['memory-review', '/memory/review'], ['memory-standing', '/memory/standing'],
  ['memory-ask', '/memory/recall'],
  ['memory-ask-results', '/memory/recall', async (page) => {
    await page.getByLabel(/Recall question/i).fill('How do we run the billing service tests?')
    await page.getByRole('button', { name: /Run recall/i }).click()
    await page.waitForTimeout(900)
  }],
  ['memory-pointers', '/memory/pointers'], ['memory-howtos', '/memory/procedures'],
  ['memory-howto-open', '/memory/procedures', async (page) => { await page.locator('[data-operational-id]').first().click(); await page.waitForTimeout(700) }], ['memory-session-start', '/memory/context'],
  ['memory-graph', '/memory/graph', async (page) => { await page.waitForTimeout(3500) }],
  ['memory-graph-focus', '/memory/graph', async (page) => {
    await page.waitForTimeout(3000)
    await page.locator('.ui-graph-canvas canvas').focus()
    await page.keyboard.press('ArrowRight')
    await page.waitForTimeout(1800)
  }],
  ['memory-library-open', '/memory/library', async (page) => { await page.locator('[data-memory-id]').first().click(); await page.waitForTimeout(700) }],
  ['memory-review-open', '/memory/review', async (page) => { await page.waitForTimeout(800) }],
  ['memory-ask-cases', '/memory/recall', async (page) => { await page.getByRole('tab', { name: 'Test questions' }).click(); await page.waitForTimeout(700) }],
  ['memory-ask-deliveries', '/memory/recall', async (page) => { await page.getByRole('tab', { name: 'Deliveries' }).click(); await page.waitForTimeout(700) }],
  ['command-box', '/memory/overview', async (page) => { await page.keyboard.press('Control+k'); await page.keyboard.type('bill'); await page.waitForTimeout(700) }],
  ['memory-health', '/memory/health'], ['memory-quality', '/memory/health?record=quality'], ['memory-privacy', '/memory/privacy'],
  ['memory-data', '/memory/data'], ['memory-clients', '/memory/clients'], ['memory-backups', '/memory/backups'],
]

function browser() {
  if (process.env.SETTINGS_CHROMIUM) return process.env.SETTINGS_CHROMIUM
  const cache = join(homedir(), '.cache', 'ms-playwright')
  const newest = readdirSync(cache).filter((d) => /^chromium-\d+$/.test(d)).sort().at(-1)
  const path = join(cache, newest, 'chrome-linux64', 'chrome')
  if (!existsSync(path)) throw new Error(`No Chromium at ${path}; set SETTINGS_CHROMIUM`)
  return path
}

mkdirSync(out, { recursive: true })
const launched = await chromium.launch({ executablePath: browser() })
const errors = []
for (const theme of themes) {
  for (const [width, height] of sizes) {
    const context = await launched.newContext({ viewport: { width, height }, colorScheme: theme === 'light' ? 'light' : 'dark', deviceScaleFactor: 1 })
    const page = await context.newPage()
    page.on('pageerror', (e) => errors.push(`${e.message}`))
    for (const [name, hash, act, query] of PAGES) {
      if (only?.length && !only.includes(name)) continue
      const sep = base.includes('?') ? '&' : '?'
      const scoped = hash.startsWith('/memory/') ? `${hash}${hash.includes('?') ? '&' : '?'}binding=bind-aurora-api` : hash
      await page.goto('about:blank')
      await page.goto(`${base}${sep}offer=${offer}${query ? `&${query}` : ''}#${scoped}`, { waitUntil: 'networkidle' })
      await page.evaluate(() => window.dispatchEvent(new HashChangeEvent('hashchange')))
      await page.waitForTimeout(1200)
      if (act) await act(page)
      const jpeg = width >= jpegFrom
      const file = join(out, `${name}-${theme}-${width}x${height}.${jpeg ? 'jpg' : 'png'}`)
      await page.screenshot(jpeg ? { path: file, type: 'jpeg', quality: 82 } : { path: file })
      console.log(file)
    }
    await context.close()
  }
}
await launched.close()
if (errors.length) console.error(`Page errors:\n${[...new Set(errors)].join('\n')}`)

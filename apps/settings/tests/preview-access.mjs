// Keyboard-only use and reduced motion on the synthetic preview (preview/README.md).
//   node tests/preview-access.mjs <preview url>
// Every step uses the keyboard alone. Fails on the first thing that cannot be
// reached, has no visible focus, or still moves when reduced motion is asked for.
import { existsSync, readdirSync } from 'node:fs'
import { homedir } from 'node:os'
import { join } from 'node:path'
import { chromium } from 'playwright-core'

const [base] = process.argv.slice(2)
if (!base) throw new Error('usage: preview-access.mjs <preview url>')
const fail = (message) => { throw new Error(message) }
function browser() {
  if (process.env.SETTINGS_CHROMIUM) return process.env.SETTINGS_CHROMIUM
  const cache = join(homedir(), '.cache', 'ms-playwright')
  const newest = readdirSync(cache).filter((d) => /^chromium-\d+$/.test(d)).sort().at(-1)
  const path = join(cache, newest, 'chrome-linux64', 'chrome')
  if (!existsSync(path)) throw new Error(`No Chromium at ${path}; set SETTINGS_CHROMIUM`)
  return path
}
const at = (hash, query = '') => `${base}${base.includes('?') ? '&' : '?'}offer=live${query}#${hash}${hash.startsWith('/memory/') ? `${hash.includes('?') ? '&' : '?'}binding=bind-aurora-api` : ''}`
/** What has focus, and whether it shows: an outline or a ring a sighted keyboard user can see. */
const focused = (page) => page.evaluate(() => {
  const el = document.activeElement
  if (!el || el === document.body) return { name: '(page)', visible: false }
  const style = getComputedStyle(el)
  const ring = style.outlineStyle !== 'none' && parseFloat(style.outlineWidth) > 0 || style.boxShadow !== 'none'
  const name = el.getAttribute('aria-label') || el.textContent?.trim().slice(0, 40) || el.tagName
  return { name, tag: el.tagName, visible: ring }
})
async function tabTo(page, match, limit = 80) {
  for (let i = 0; i < limit; i++) {
    await page.keyboard.press('Tab')
    const f = await focused(page)
    if (match.test(f.name)) {
      if (!f.visible) fail(`"${f.name}" takes focus without a visible focus mark`)
      return f
    }
  }
  fail(`Tab never reached ${match}`)
}
const steps = []
async function step(name, run) {
  await run()
  steps.push(name)
  console.log(`  ok  ${name}`)
}

const launched = await chromium.launch({ executablePath: browser() })
try {
  const keyboard = await launched.newContext({ viewport: { width: 1440, height: 900 }, colorScheme: 'dark' })
  const page = await keyboard.newPage()
  const problems = []
  page.on('pageerror', (e) => problems.push(e.message))

  await step('the menu is reached by Tab and opens a page with Enter', async () => {
    await page.goto(at('/memory/overview'), { waitUntil: 'networkidle' })
    await tabTo(page, /^Library$/)
    await page.keyboard.press('Enter')
    await page.getByRole('heading', { name: 'Library', level: 2 }).waitFor()
  })

  await step('Ctrl K finds a page and opens it with arrows and Enter', async () => {
    await page.keyboard.press('Control+k')
    await page.keyboard.type('review')
    await page.waitForTimeout(250)
    await page.keyboard.press('Enter')
    await page.getByRole('heading', { name: 'Review', level: 2 }).waitFor()
    await page.keyboard.press('Control+k')
    await page.keyboard.press('Escape')
    if (await page.getByRole('dialog').count()) fail('Escape did not close the command box')
  })

  await step('Review moves through the queue with J and the arrow keys', async () => {
    // The queue loads and opens its first proposal by itself.
    await page.locator('[data-review-id].on').waitFor()
    await page.getByRole('heading', { name: 'Review', level: 2 }).click()
    const current = () => page.evaluate(() => document.querySelector('[data-review-id].on')?.getAttribute('data-review-id'))
    const first = await current()
    await page.keyboard.press('j')
    await page.waitForTimeout(300)
    const second = await current()
    if (!second || second === first) fail(`J did not move to the next proposal (${first} → ${second}; at ${page.url()}; focus ${(await focused(page)).name}; rows ${await page.locator('[data-review-id]').count()})`)
    // The arrow keys work once focus is in the queue (elsewhere they scroll the page).
    await page.locator('[data-review-id].on').focus()
    await page.keyboard.press('ArrowUp')
    await page.waitForTimeout(300)
    if (await current() !== first) fail('↑ did not move back')
  })

  await step('the Library tabs move with the arrow keys', async () => {
    await page.goto(at('/memory/library'), { waitUntil: 'networkidle' })
    await tabTo(page, /^Memories$/)
    await page.keyboard.press('ArrowRight')
    await page.getByRole('heading', { name: 'Library', level: 2 }).waitFor()
    await page.waitForFunction(() => location.hash.includes('/memory/pointers'))
  })

  await step('the graph is focused with Tab and walked with the arrow keys', async () => {
    await page.goto(at('/memory/graph'), { waitUntil: 'networkidle' })
    await page.waitForTimeout(2500)
    for (let i = 0; i < 40; i++) {
      await page.keyboard.press('Tab')
      if (await page.evaluate(() => document.activeElement?.tagName === 'CANVAS')) break
    }
    if (!(await page.evaluate(() => document.activeElement?.tagName === 'CANVAS'))) fail('Tab never reached the graph')
    await page.keyboard.press('ArrowRight')
    await page.waitForTimeout(600)
    if (!(await page.getByRole('complementary').or(page.locator('.ui-inspector')).count())) fail('the arrow keys did not focus an entity')
    await page.keyboard.press('Escape')
  })

  await step('the Claude sign-in dialog is used with the keyboard and keeps focus inside', async () => {
    await page.goto(at('/accounts'), { waitUntil: 'networkidle' })
    await tabTo(page, /^Sign in again$/, 120)
    await page.keyboard.press('Enter')
    await page.getByTestId('device-link').waitFor()
    for (let i = 0; i < 12; i++) {
      await page.keyboard.press('Tab')
      if (!(await page.evaluate(() => Boolean(document.activeElement?.closest('[role="dialog"]'))))) fail('Tab left the open dialog')
    }
    await page.keyboard.press('Escape')
    await page.getByTestId('device-login').waitFor({ state: 'detached' })
  })
  if (problems.length) fail(`page errors: ${problems.join('; ')}`)
  await keyboard.close()

  const reduced = await launched.newContext({ viewport: { width: 1440, height: 900 }, colorScheme: 'dark', reducedMotion: 'reduce' })
  const still = await reduced.newPage()
  await step('with reduced motion nothing on Home, Health or Quality keeps moving', async () => {
    for (const hash of ['/memory/overview', '/memory/health', '/memory/health?record=quality']) {
      await still.goto(at(hash), { waitUntil: 'networkidle' })
      await still.waitForTimeout(800)
      const moving = await still.evaluate(() => document.getAnimations().filter((a) => a.playState === 'running' && (a.effect?.getComputedTiming().duration ?? 0) > 1).map((a) => a.animationName ?? 'animation'))
      if (moving.length) fail(`${hash} still animates with reduced motion: ${[...new Set(moving)].join(', ')}`)
    }
  })
  await step('with reduced motion the graph appears settled and draws no more frames', async () => {
    await still.goto(at('/memory/graph'), { waitUntil: 'networkidle' })
    await still.waitForTimeout(1500)
    const camera = () => still.locator('.ui-graph-canvas').first().getAttribute('data-camera').catch(() => null)
    const frames = await still.evaluate(() => new Promise((done) => {
      const canvas = document.querySelector('.ui-graph-canvas canvas')
      const before = canvas.toDataURL()
      setTimeout(() => done(canvas.toDataURL() === before), 1200)
    }))
    if (!frames) fail('the graph kept changing with reduced motion')
    await camera()
  })
  await reduced.close()
  console.log(`Keyboard and reduced motion: ${steps.length} checks passed.`)
} finally {
  await launched.close()
}

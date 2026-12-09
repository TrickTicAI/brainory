// Frame times of the busiest screens, on the synthetic preview (preview/README.md).
//   node tests/perf-frames.mjs <preview url> [--cpu 1,4] [--json FILE]
// Records every animation frame while the graph lays out 300 entities and is
// panned, while Home animates, and while a long Library scrolls. `--cpu 4`
// also runs each with the processor slowed four times, as on a slower laptop.
// The preview must already be running (`npm run preview:synthetic`).
import { existsSync, readdirSync, writeFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { join } from 'node:path'
import { chromium } from 'playwright-core'

const [base, ...rest] = process.argv.slice(2)
if (!base) throw new Error('usage: perf-frames.mjs <preview url> [--cpu 1,4] [--json FILE]')
const option = (name, fallback) => {
  const at = rest.indexOf(`--${name}`)
  return at >= 0 ? rest[at + 1] : fallback
}
const rates = option('cpu', '1,4').split(',').map(Number)

function browser() {
  if (process.env.SETTINGS_CHROMIUM) return process.env.SETTINGS_CHROMIUM
  const cache = join(homedir(), '.cache', 'ms-playwright')
  const newest = readdirSync(cache).filter((d) => /^chromium-\d+$/.test(d)).sort().at(-1)
  const path = join(cache, newest, 'chrome-linux64', 'chrome')
  if (!existsSync(path)) throw new Error(`No Chromium at ${path}; set SETTINGS_CHROMIUM`)
  return path
}

/** Every frame's length in milliseconds, from requestAnimationFrame, while `act` runs. */
async function frames(page, act) {
  await page.evaluate(() => {
    window.__frames = []
    let last = performance.now()
    const tick = (now) => {
      window.__frames.push(now - last)
      last = now
      if (window.__recording) requestAnimationFrame(tick)
    }
    window.__recording = true
    requestAnimationFrame(tick)
  })
  await act()
  return page.evaluate(() => { window.__recording = false; return window.__frames.slice(1) })
}
function stats(list) {
  const sorted = [...list].sort((a, b) => a - b)
  const at = (q) => sorted[Math.min(sorted.length - 1, Math.floor(q * sorted.length))]
  const long = list.filter((ms) => ms > 25).length
  return { frames: list.length, p50: +at(0.5).toFixed(1), p95: +at(0.95).toFixed(1), max: +sorted.at(-1).toFixed(1), over25ms: +(100 * long / list.length).toFixed(1) }
}

const SCENES = [
  ['Graph, 300 entities: layout settling', '/memory/graph?binding=bind-aurora-api', 'entities=300', async (page) => {
    await page.waitForTimeout(4000)
  }],
  ['Graph, 300 entities: panning and zooming', '/memory/graph?binding=bind-aurora-api', 'entities=300', async (page) => {
    await page.waitForTimeout(4500)
    const box = await page.locator('.ui-graph-canvas canvas').boundingBox()
    return async () => {
      await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
      await page.mouse.down()
      for (let i = 0; i < 60; i++) await page.mouse.move(box.x + box.width / 2 + i * 4, box.y + box.height / 2 + i * 2, { steps: 1 })
      await page.mouse.up()
      for (let i = 0; i < 10; i++) { await page.mouse.wheel(0, -120); await page.waitForTimeout(60) }
    }
  }],
  ['Home: flow and live feed animating', '/memory/overview?binding=bind-aurora-api', '', async (page) => {
    await page.waitForTimeout(3000)
  }],
  ['Library: scrolling a long list', '/memory/library?binding=bind-aurora-api', '', async (page) => {
    await page.waitForTimeout(1200)
    // Scrolled a little every frame inside the page, as a trackpad does; synthetic
    // wheel events in headless Chromium add pauses of their own.
    return () => page.evaluate(() => new Promise((done) => {
      const box = document.querySelector('.settings-content') ?? document.scrollingElement
      const end = performance.now() + 2500
      const step = () => { box.scrollTop += 18; if (performance.now() < end) requestAnimationFrame(step); else done() }
      requestAnimationFrame(step)
    }))
  }],
]

const launched = await chromium.launch({ executablePath: browser() })
const results = []
for (const rate of rates) {
  for (const [name, hash, query, prepare] of SCENES) {
    const context = await launched.newContext({ viewport: { width: 1440, height: 900 }, colorScheme: 'dark', deviceScaleFactor: 1 })
    const page = await context.newPage()
    const cdp = await context.newCDPSession(page)
    const sep = base.includes('?') ? '&' : '?'
    await page.goto(`${base}${sep}offer=live${query ? `&${query}` : ''}#${hash}`, { waitUntil: 'networkidle' })
    await page.evaluate(() => window.dispatchEvent(new HashChangeEvent('hashchange')))
    await page.mouse.move(720, 450)
    if (rate > 1) await cdp.send('Emulation.setCPUThrottlingRate', { rate })
    let list
    if (name.includes('settling')) {
      list = await frames(page, () => prepare(page))
    } else {
      const act = (await prepare(page)) ?? (() => page.waitForTimeout(3000))
      list = await frames(page, act)
    }
    results.push({ scene: name, cpu: rate === 1 ? 'normal' : `${rate}x slower`, ...stats(list) })
    await context.close()
  }
}
await launched.close()
console.table(results)
const json = option('json', '')
if (json) writeFileSync(json, JSON.stringify(results, null, 1))

// The existing standalone browser scripts have named sequential steps rather
// than a Playwright Test runner. Preserve those steps and emit equivalent JUnit.
import { mkdirSync, writeFileSync, renameSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
const root = fileURLToPath(new URL('../../../', import.meta.url))
const records = new Map()
const xml = value => String(value).replace(/[^\x09\x0a\x0d\x20-\ud7ff\ue000-\ufffd\u{10000}-\u{10ffff}]/gu, '')
  .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;')
// The step a journey is in, for settings_journey.py to name if the run times out or dies outside a step.
export function begin(name) {
  if (!process.env.MEMORY_JOURNEY_STEP) return
  try { writeFileSync(process.env.MEMORY_JOURNEY_STEP, String(name)) } catch { console.error('Journey step marker unavailable') }
}
export function result(file, name, started, error) {
  const check = process.env.MEMORY_TEST_CHECK
  if (!check) return
  try {
    const cases = records.get(file) ?? []
    records.set(file, cases)
    // Truncate by UTF-8 bytes; XML replacement also removes a split surrogate.
    const message = error ? Buffer.from(String(error.message ?? error)).subarray(0, 4096).toString('utf8') : ''
    cases.push(`<testcase classname="${xml(file)}" name="${xml(name)}" file="${xml(file)}" time="${(Date.now() - started) / 1000}">${error ? `<failure message="${xml(message)}">${xml(message)}</failure>` : ''}</testcase>`)
    const directory = process.env.RS_TEST_RESULTS_DIR || resolve(root, '.validation/results', check)
    const path = resolve(directory, `${check}-${file.split('/').at(-1)}.xml`)
    mkdirSync(dirname(path), { recursive: true })
    writeFileSync(path + '.tmp', `<?xml version="1.0" encoding="UTF-8"?><testsuite name="${xml(check)}" tests="${cases.length}">${cases.join('')}</testsuite>`)
    renameSync(path + '.tmp', path)
  } catch { console.error(`JUnit report unavailable: ${check}`) }
}

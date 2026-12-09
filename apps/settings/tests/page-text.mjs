// The text a screenshot shows, saved beside it so it can be checked for private
// details (scripts/ops/public/screenshots.py). Only when SETTINGS_PAGE_TEXT is
// set: every frame's visible text plus the values of its fields, which a
// screenshot shows but innerText leaves out.
import { writeFileSync } from 'node:fs'

export async function savePageText(page, png) {
  if (!process.env.SETTINGS_PAGE_TEXT) return
  const parts = []
  for (const frame of page.frames()) {
    parts.push(await frame.evaluate(() => [
      document.body?.innerText ?? '',
      ...[...document.querySelectorAll('input, textarea')].map(field => field.value),
    ].join('\n')).catch(() => ''))
  }
  writeFileSync(png.replace(/\.png$/, '.txt'), parts.join('\n'))
}

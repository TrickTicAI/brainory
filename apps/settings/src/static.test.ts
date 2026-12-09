import { readFileSync, readdirSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'
import { ApiError } from './api/client'
import { errorWords } from './words'

const SRC = join(process.cwd(), 'src')
const read = (path: string) => readFileSync(join(SRC, path), 'utf8')
function sources(directory = ''): string[] {
  return readdirSync(join(SRC, directory), { withFileTypes: true }).flatMap(entry => {
    const path = join(directory, entry.name)
    return entry.isDirectory() ? sources(path) : /\.tsx?$/.test(entry.name) && !entry.name.includes('.test.') ? [path] : []
  })
}

describe('the look', () => {
  const base = read('styles/base.css')
  const all = base + read('styles/settings.css')

  it('uses no viewport-height unit, so a phone browser bar cannot hide controls', () => {
    expect(all.match(/\d(?:d|s|l)?v(?:h|min|max)\b/g)).toBeNull()
  })

  it('defines every colour for both themes', () => {
    const names = (block: string) => [...block.matchAll(/(--[a-z-]+):/g)].map(match => match[1]).filter(name => !name.startsWith('--font')).sort()
    const dark = base.slice(base.indexOf(':root {'), base.indexOf(":root[data-theme-kind='light']"))
    const light = base.slice(base.indexOf(":root[data-theme-kind='light']"), base.indexOf('* { box-sizing'))
    expect(names(light)).toEqual(names(dark))
    expect(names(dark)).toContain('--danger')
  })

  it('loads nothing from another site', () => {
    expect(all).not.toMatch(/url\(|@import/)
    expect(read('../index.html')).not.toMatch(/https?:\/\//)
  })
})

describe('pop-ups', () => {
  it("has only the confirm, the sign-in and Home's Remember", () => {
    expect(sources().filter(path => /<Dialog[\s>]/.test(read(path)))).toEqual(['kit.tsx', 'memory/overview/Overview.tsx', 'pages/DeviceLogin.tsx'])
    expect(sources().filter(path => /window\.(alert|confirm|prompt)|showModal\(/.test(read(path)))).toEqual([])
  })
})

describe('the built site', () => {
  it('talks to the real service: nothing it ships reaches the test backend', () => {
    const shipped = sources().filter(path => !path.startsWith('fake'))
    expect(shipped.filter(path => /from '\.{1,2}\/(?:.*\/)?fake\//.test(read(path)))).toEqual([])
    expect(read('main.tsx')).toContain('createClient(window.fetch.bind(window))')
  })

  it('builds every request address relative to the page, so the same files work under embed/', () => {
    // An absolute address from a framed page would leave /embed/ and reach the owner's own sign-in.
    const shipped = sources().filter(path => !path.startsWith('fake'))
    const absolute = shipped.filter(path => /fetch\(\s*[`'"]\/|transport\(\s*[`'"]\/|fetch\(`\$\{ROOT\}/.test(read(path)))
    expect(absolute).toEqual([])
    expect(read('api/client.ts')).toContain("export const API_BASE = 'api/settings/v1'")
    expect(read('memory/client.ts')).toContain("export const BASE = 'api/memory/v1'")
    // The only places that send a request are the two clients and the export download.
    expect(shipped.filter(path => /\bfetch\(/.test(read(path))).sort()).toEqual(['memory/client.ts', 'memory/data-controls/Download.tsx'])
  })

  it('keeps the wire shapes behind the client', () => {
    const readers = sources().filter(path => /from '\.{1,2}\/(?:api\/)?wire'/.test(read(path)))
    expect(readers.sort()).toEqual(['api/client.ts', 'fake/backend.ts', 'fake/catalog.ts', 'fake/scenarios.ts'])
  })
})

describe('words', () => {
  it('turns every refusal the service can send into plain words', () => {
    const fallback = errorWords(new ApiError('something_new', 500))
    // Sign-in (memory-settings-signin.md), the settings API (memory-settings-api.md) and the client's own two.
    for (const code of ['network', 'sign_in_required', 'invalid_credentials', 'too_many_attempts', 'setup_refused', 'password_not_acceptable', 'origin_denied',
      'invalid_request', 'policy_denied', 'not_found', 'revision_conflict', 'test_required', 'credential_untestable', 'rate_limited', 'outcome_unknown',
      'policy_changed', 'coverage_incomplete', 'account_not_ready', 'secret_missing', 'no_selection']) {
      const words = errorWords(new ApiError(code, 400, 300))
      expect(words, code).not.toBe(fallback)
      expect(words, code).toMatch(/\.$/)
      expect(words, code).not.toContain(code)
      expect(words, code).not.toMatch(/error|exception|\b[45]\d\d\b|null|undefined/i)
    }
    expect(errorWords(new ApiError('too_many_attempts', 429, 300))).toContain('5 minutes')
    expect(fallback).toMatch(/Try again/)
    expect(errorWords(new TypeError('x'))).toMatch(/Reload/)
  })
})

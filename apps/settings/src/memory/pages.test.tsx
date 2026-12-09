import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { App } from '../App'
import { createClient } from '../api/client'
import { createFakeBackend } from '../fake/backend'
import type { Capabilities, Scope } from './types'

const NOW = Date.UTC(2026, 9, 11, 12)
const scope = (binding: string, type: string, project: string) => ({
  tenant_id: 't1', actor_id: 'a1', authority_id: 'v1', authority_epoch: 1, binding_id: binding, binding_revision: 1, grant_revision: 1,
  repository_id: null, scope_type: type, upstream_owner_id: 'owner', upstream_project_id: project, capabilities: ['memory.inspect'],
  sensitivities: ['normal'], read_only: false,
}) as Scope
const OWN = scope('own', 'global_user', 'owner')
/** Home's "Waiting for review" tile. */
const waiting = async () => (await screen.findByText('Waiting for review')).parentElement?.textContent ?? ''
const ALPHA = scope('alpha', 'project', 'alpha')
const FENCE = { policy_epochs: [1, 1, 1], permission_revision: 1, deletion_watermark: 0, mode: 'learn' as const, paused: false }
const soon = (seconds: number) => Date.now() / 1000 + seconds

afterEach(() => vi.unstubAllGlobals())

/** The site signed in, with the memory service answering what `answer` says. */
function open(hash: string, answer: (path: string, binding: string | null) => unknown) {
  window.location.hash = hash
  const calls: { path: string; binding: string | null; credentials?: string }[] = []
  vi.stubGlobal('fetch', vi.fn(async (address: string, init: RequestInit = {}) => {
    const path = address.replace(/^api\/memory\/v1/, '')
    const binding = (init.headers as Record<string, string>)['X-Memory-Binding'] ?? null
    calls.push({ path, binding, credentials: init.credentials })
    const body = answer(path, binding)
    return body instanceof Response ? body : new Response(JSON.stringify(body))
  }))
  const backend = createFakeBackend({ scenario: 'working', now: () => NOW })
  render(<App api={createClient(backend.transport)} pollMs={15} now={() => NOW} embedded={false} />)
  return calls
}
const capabilities = (binding: Scope, operations: string[], seconds = 60): Capabilities =>
  ({ scope: binding, operations, fence: FENCE, expires_at: soon(seconds), coverage_complete: false })
const standard = (operations: string[], seconds?: number) => (path: string, binding: string | null) => {
  if (path === '/bindings') return { items: [{ scope: ALPHA, expires_at: soon(3600) }, { scope: OWN, expires_at: soon(3600) }] }
  if (path === '/controls/capabilities') return capabilities(binding === 'alpha' ? ALPHA : OWN, operations, seconds)
  if (path === '/stats') return { pending_candidates: 3 }
  return new Response(JSON.stringify({ code: 'coverage_incomplete' }), { status: 503 })
}

describe('the memory screens as pages of the site', () => {
  it("open on the owner's own memory, with the session and no credential of their own", async () => {
    const calls = open('#/memory/overview', standard(['GET /api/v1/memory/stats']))
    // The first page of the file loads the screens' code; under a parallel suite that exceeds the 1 s default.
    await screen.findByRole('heading', { name: 'Home' }, { timeout: 15_000 })
    // No project in the address: the owner's own memory is chosen and written into it.
    await waitFor(() => expect(window.location.hash).toBe('#/memory/overview?binding=own'))
    expect((screen.getByLabelText('Project') as HTMLSelectElement).value).toBe('own')
    await waitFor(async () => expect(await waiting()).toContain('3'))
    expect(calls.every(call => call.credentials === 'same-origin')).toBe(true)
    expect(calls.find(call => call.path === '/stats')?.binding).toBe('own')
    expect(screen.getByRole('link', { name: 'Home' }).getAttribute('aria-current')).toBe('page')
    // The menu keeps the project the owner is looking at.
    expect(screen.getByRole('link', { name: 'Library' }).getAttribute('href')).toBe('#/memory/library?binding=own')

    fireEvent.change(screen.getByLabelText('Project'), { target: { value: 'alpha' } })
    await waitFor(() => expect(window.location.hash).toBe('#/memory/overview?binding=alpha'))
    await waitFor(() => expect(calls.filter(call => call.path === '/stats').at(-1)?.binding).toBe('alpha'))
  })

  it('say plainly when the service does not offer a screen, instead of failing', async () => {
    const calls = open('#/memory/backups?binding=own', standard([]))
    await screen.findByRole('heading', { name: 'Storage & recovery' })
    // One banner names what is missing and the card that brings it; nothing on the page pretends.
    await waitFor(() => {
      const banner = screen.getByRole('status')
      expect(banner.textContent).toContain('This needs a memory service update')
      expect(banner.textContent).toContain('EX-63')
    })
    // An operation the capability answer does not list is never even asked for.
    expect(calls.some(call => call.path.startsWith('/operations'))).toBe(false)
    expect(screen.queryByRole('alert')).toBeNull()
  })

  it('send the two replaced ADE screens to the settings pages', async () => {
    open('#/memory/overview?binding=own', standard([]))
    fireEvent.click(await screen.findByRole('link', { name: 'Open Models' }))
    await waitFor(() => expect(window.location.hash).toBe('#/models'))
    await screen.findByRole('heading', { name: 'Models', level: 2 })
  })

  it('leave a menu click made while the projects load where it went', async () => {
    // The owner presses Models after the project list is drawn but before Home writes its project into the address.
    const moved = new MutationObserver(() => {
      if (!screen.queryByRole('option', { name: 'Your own memory (every project)' })) return
      moved.disconnect()
      window.history.pushState(null, '', '#/models')
      setTimeout(() => window.dispatchEvent(new Event('hashchange')), 20)
    })
    moved.observe(document.body, { childList: true, subtree: true })
    open('#/memory/overview', standard([]))
    await screen.findByRole('heading', { name: 'Models', level: 2 })
    expect(window.location.hash).toBe('#/models')
  })

  it('stay open past one capability answer while the standing is unchanged, and clear when it changes', async () => {
    let fence = FENCE
    const calls = open('#/memory/overview?binding=own', (path, binding) => {
      if (path === '/controls/capabilities') return { ...capabilities(OWN, ['GET /api/v1/memory/stats'], 11.2), fence }
      return standard([])(path, binding)
    })
    await waitFor(async () => expect(await waiting()).toContain('3'))
    const asked = () => calls.filter(call => call.path === '/controls/capabilities').length
    // The page asked once, and the header's health mark once for itself.
    await waitFor(() => expect(asked()).toBe(2))
    // The answer is renewed before it lapses and the page keeps what it shows.
    await waitFor(() => expect(asked()).toBe(3), { timeout: 4000 })
    expect(await waiting()).toContain('3')
    expect(calls.filter(call => call.path === '/stats')).toHaveLength(1)
    // The policy changed underneath: what was on screen is cleared.
    fence = { ...FENCE, mode: 'off' as never, paused: true }
    await screen.findByText(/What was on screen was cleared/, undefined, { timeout: 4000 })
    expect(screen.queryByText('Waiting for review')).toBeNull()
  }, 12000)
})

import { afterEach, describe, expect, it, vi } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryClient, MemoryError, extension, onSignedOut, supports } from './client'
import { memoryHash, memoryLocation, siteHref } from './navigation'
import { Failure } from './resource'
import { ApplicabilityLabel } from './library/Library'
import { Coverage } from './privacy/Privacy'
import type { Capabilities, Item, Scope } from './types'
afterEach(() => vi.unstubAllGlobals())
describe('memory isolation and transport', () => {
  it('links contain opaque locations, never filters or text', () => {
    expect(memoryLocation('#/memory/library?binding=a&item=b&query=secret')).toEqual({
      page: 'library',
      binding: 'a',
      item: 'b',
    })
    expect(memoryHash({ page: 'library', binding: 'a', item: 'b' })).toBe('#/memory/library?binding=a&item=b')
    expect(memoryHash({ page: 'review' })).toBe('#/memory/review')
    expect(memoryLocation('#/memory/library?item=secret%20text')?.item).toBeUndefined()
    // A settings page, an unknown screen and the two screens the settings pages replaced are not memory screens.
    for (const hash of ['#/models', '#/memory/nowhere', '#/memory/setup', '#/memory/settings', '#memory=library'])
      expect(memoryLocation(hash)).toBeUndefined()
    expect(siteHref('setup')).toBe('#/overview')
    expect(siteHref('settings', 'models')).toBe('#/models')
    expect(siteHref('settings')).toBe('#/memory/clients')
  })
  it('uses the sign-in the browser holds and never sends a credential of its own', async () => {
    const fetcher = vi.fn().mockResolvedValue(new Response('{}'))
    vi.stubGlobal('fetch', fetcher)
    await new MemoryClient('binding-a').request('/items', new AbortController().signal)
    const [address, init] = fetcher.mock.calls[0]
    // Relative, so the same build works at the site's address and under embed/.
    expect(address).toBe('api/memory/v1/items')
    expect(init.credentials).toBe('same-origin')
    expect(Object.keys(init.headers).map((name) => name.toLowerCase())).not.toContain('authorization')
  })
  it('tells the site when the sign-in ended', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue(new Response(JSON.stringify({ code: 'sign_in_required' }), { status: 401 })),
    )
    const ended = vi.fn()
    onSignedOut(ended)
    await expect(new MemoryClient('a').request('/items', new AbortController().signal)).rejects.toMatchObject({
      code: 'sign_in_required',
    })
    expect(ended).toHaveBeenCalledOnce()
    onSignedOut(undefined)
  })
  it('effectful requests bind policy, revision, selected scope and caller-stable key', async () => {
    const fetcher = vi.fn().mockResolvedValue(new Response('{}'))
    vi.stubGlobal('fetch', fetcher)
    const c = new MemoryClient('binding-a'),
      controller = new AbortController()
    await c.request('/items/a', controller.signal, {
      method: 'PATCH',
      path: '/items/a',
      body: { operation: 'pin', pinned: true },
      revision: 7,
      key: 'stable',
      fence: { policy_epochs: [2, 3], permission_revision: 1, deletion_watermark: 0, mode: 'read_only', paused: false },
    })
    expect(fetcher.mock.calls[0][1]).toMatchObject({
      cache: 'no-store',
      credentials: 'same-origin',
      headers: {
        'X-Memory-Binding': 'binding-a',
        'Idempotency-Key': 'stable',
        'If-Match': '"7"',
        'X-Memory-Policy-Epochs': '[2,3]',
      },
    })
  })
  it('does not turn network failure into mutation success', async () => {
    vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new TypeError('network')))
    await expect(
      new MemoryClient('a').request('/items/a', new AbortController().signal, {
        method: 'PATCH',
        path: '/items/a',
        body: {},
        key: 'same',
        fence: { policy_epochs: [1], permission_revision: 1, deletion_watermark: 0, mode: 'learn', paused: false },
      }),
    ).rejects.toMatchObject({ code: 'outcome_unknown' })
  })
  it('does not expose upstream free text in errors', async () => {
    vi.stubGlobal(
      'fetch',
      vi
        .fn()
        .mockResolvedValue(
          new Response(JSON.stringify({ code: 'capability_denied', message: 'private secret' }), { status: 403 }),
        ),
    )
    await expect(new MemoryClient('a').capabilities(new AbortController().signal)).rejects.toEqual(
      new MemoryError('capability_denied', 403),
    )
  })
  it('expired, missing and wrong namespace capabilities never enable writes', () => {
    const c = {
      operations: ['PATCH /api/v1/memory/items/{item_id}'],
      expires_at: Date.now() / 1000 + 30,
    } as Capabilities
    expect(supports(c, 'PATCH', '/items/{item_id}')).toBe(true)
    expect(extension(c, 'PATCH', '/items/{item_id}')).toBe(false)
    expect(supports({ ...c, expires_at: 1 }, 'PATCH', '/items/{item_id}')).toBe(false)
    expect(supports(undefined, 'PATCH', '/items/{item_id}')).toBe(false)
  })
  it('shows legacy provenance and does not guess a workspace', () => {
    const label = renderToStaticMarkup(<ApplicabilityLabel item={{ scope: { type: 'project', id: 'a' } } as Item} />)
    expect(label).toContain('no workspace recorded')
    expect(label).not.toMatch(/workspace [^r]|commit/)
  })
  it('names where this service\'s own items apply, never "undefined"', () => {
    const label = (applicability: Item['applicability']) =>
      renderToStaticMarkup(<ApplicabilityLabel item={{ scope: { type: 'project', id: 'a' }, applicability } as Item} />)
    expect(label({ kind: 'project' })).toContain('Applies to this project')
    expect(label({ kind: 'owner_preference' })).toContain('Applies to all your work')
    const workspace = label({ kind: 'workspace', observation: { branch_ref: 'main', commit_oid: '0123456789abcdef', dirty: true } })
    expect(workspace).toContain('Applies to one workspace · main · dirty tree · 0123456789ab')
    expect(label({ kind: 'project' })).not.toContain('undefined')
  })
  it('comparison follows immutable successors and rejects cycles', async () => {
    const c = new MemoryClient('a')
    const detail = (id: string, next?: string) =>
      ({ item: { id, superseded_by_id: next } }) as Awaited<ReturnType<MemoryClient['detail']>>
    const read = vi.spyOn(c, 'detail').mockResolvedValueOnce(detail('old', 'new')).mockResolvedValueOnce(detail('new'))
    expect((await c.currentDetail('old', new AbortController().signal)).item.id).toBe('new')
    read.mockResolvedValue(detail('old', 'old'))
    await expect(c.currentDetail('old', new AbortController().signal)).rejects.toMatchObject({
      code: 'upstream_invalid_response',
    })
  })
  it('an operation the service does not offer is said plainly, with no alarm and nothing to retry', () => {
    const unoffered = renderToStaticMarkup(<Failure error={new MemoryError('coverage_incomplete', 503)} retry={() => {}} />)
    expect(unoffered).toContain('This memory service does not offer this yet. Nothing was changed.')
    expect(unoffered).toContain('role="status"')
    expect(unoffered).not.toMatch(/role="alert"|Retry|<button/)
    // A real failure still alarms and can be retried.
    const failed = renderToStaticMarkup(<Failure error={new MemoryError('unavailable', 503)} retry={() => {}} />)
    expect(failed).toContain('role="alert"')
    expect(failed).toContain('Retry')
  })
  it('pending coverage is never a protection claim', () => {
    expect(
      renderToStaticMarkup(
        <Coverage
          caps={
            {
              scope: {} as Scope,
              operations: [],
              coverage_complete: false,
              expires_at: Date.now() / 1000 + 60,
              fence: { mode: 'off', paused: true, policy_epochs: [1], permission_revision: 1, deletion_watermark: 0 },
            } as Capabilities
          }
        />,
      ),
    ).toContain('full protection is not confirmed')
  })
})

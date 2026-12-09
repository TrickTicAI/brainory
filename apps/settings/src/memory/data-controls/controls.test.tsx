import { afterEach, describe, expect, it, vi } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryClient } from '../client'
import type { Capabilities } from '../types'
import { available, permitted } from '../settings/operations'
import { clientEvidence } from '../clients/Clients'
import { restoreLabel, validConfiguration, type Configuration } from '../backups/types'
import { selector, validPreview, type Preview } from './types'
import { download } from './Download'
import { DataControls } from './DataControls'
const caps = {
  expires_at: Date.now() / 1000 + 60,
  coverage_complete: true,
  fence: { policy_epochs: [1] },
  scope: { read_only: false, capabilities: ['memory.export'] },
  operations: ['POST /api/memory/v1/data/exports'],
} as Capabilities
const config: Configuration = {
  enabled: false,
  backup_kind: 'database',
  interval_seconds: 86400,
  retention_count: 7,
  verify_restore: true,
  nextcloud: null,
}
afterEach(() => vi.unstubAllGlobals())
describe('operations evidence and guards', () => {
  it('requires exact auxiliary route, current capability, revision and grant', () => {
    const v = { revision: 2, allowed_actions: ['export'] }
    expect(permitted(caps, v, 'export', 'POST', '/api/memory/v1/data/exports')).toBe(true)
    expect(permitted(caps, {}, 'export', 'POST', '/api/memory/v1/data/exports')).toBe(false)
    expect(available(caps, 'POST', '/api/v1/memory/data/exports')).toBe(false)
    expect(permitted({ ...caps, expires_at: 1 }, v, 'export', 'POST', '/api/memory/v1/data/exports')).toBe(
      false,
    )
    expect(
      permitted(
        { ...caps, scope: { ...caps.scope, read_only: true } },
        v,
        'export',
        'POST',
        '/api/memory/v1/data/exports',
      ),
    ).toBe(false)
  })
  it('validates backup drafts without requiring the scheduled toggle for manual runs', () => {
    expect(validConfiguration(config)).toBe(true)
    for (const c of [
      { ...config, retention_count: 0 },
      { ...config, interval_seconds: NaN },
      { ...config, interval_seconds: 0 },
    ])
      expect(validConfiguration(c)).toBe(false)
    const nextcloud = {
      kind: 'nextcloud_webdav' as const,
      enabled: true,
      base_url: 'https://storage.invalid',
      username: 'fixture',
      backup_path: 'backups',
      credential_secret_ref: 'secret_ref',
    }
    expect(validConfiguration({ ...config, nextcloud })).toBe(true)
    expect(
      validConfiguration({
        ...config,
        nextcloud: { ...nextcloud, base_url: 'https://user:password@storage.invalid' },
      }),
    ).toBe(false)
    expect(validConfiguration({ ...config, nextcloud: { ...nextcloud, backup_path: '../x' } })).toBe(false)
  })
  it('does not turn a successful dump or an old proof into verified recovery', () => {
    const b = {
      id: 'b',
      status: 'restore_verified',
      started_at: '',
      backup_kind: 'database',
      restore_verified_at: 'today',
      archive_digest: 'abc',
      verified_archive_digest: 'old',
    }
    expect(restoreLabel(b)).toContain('not verified')
    expect(restoreLabel({ ...b, verified_archive_digest: 'abc' })).toContain('verified for this archive')
  })
  it('keeps wrong-home, stale and revoked evidence distinct', () => {
    const r = {
      host_id: 'h',
      target_home: '/fixture/owner',
      status: {
        host_id: 'h',
        client_home: '/fixture/service',
        client_account: 'service',
        overall_state: 'healthy',
        checked_at: new Date().toISOString(),
        reported_at: new Date().toISOString(),
        components: {},
      },
    }
    expect(clientEvidence(r)).toContain('another client home')
    expect(clientEvidence({ ...r, target_home: '/fixture/service' })).toContain('Reported healthy')
    expect(
      clientEvidence({ ...r, target_home: undefined, status: { ...r.status, checked_at: '2000-01-01' } }),
    ).toContain('Stale')
    expect(
      clientEvidence({ ...r, target_home: undefined, status: { ...r.status, overall_state: 'revoked' } }),
    ).toContain('revoked')
  })
  it('binds complete manifests to the exact reviewed selector and operation', () => {
    expect(selector('item', '../x')).toBeUndefined()
    expect(selector('scope', '')).toEqual({ kind: 'scope', ids: [] })
    const selected = { kind: 'item' as const, ids: ['i1'] }
    const p = {
      id: 'p1',
      operation: 'export',
      digest: 'digest',
      revision: 2,
      expires_at: 100,
      complete: true,
      selector: selected,
      families: [{ family: 'D1', count: 1, disposition: 'included' }],
      shared_records: '',
      backup_retention: '',
      managed_copies: '',
      external_copies: '',
      model_artifacts: '',
    } as Preview
    expect(validPreview(p, 'export', selected)).toBe(true)
    expect(validPreview(p, 'erase', selected)).toBe(false)
    expect(validPreview(p, 'export', { ...selected, ids: ['i2'] })).toBe(false)
  })
  it('shows archive as a different workflow and unsupported export as unavailable', () => {
    const markup = renderToStaticMarkup(
      <DataControls
        client={new MemoryClient('binding')}
        caps={{ ...caps, operations: [] }}
        navigate={() => {}}
        openItem={() => {}}
      />,
    )
    expect(markup).toContain('Archive in Library')
    expect(markup).toContain('No operation is simulated')
    expect(markup).not.toContain('fixture')
  })
})
describe('authenticated export downloads', () => {
  it('rejects expired handles before transport and never follows a supplied URL', async () => {
    const fetch = vi.fn()
    vi.stubGlobal('fetch', fetch)
    const c = new MemoryClient('binding')
    await expect(
      download(c, 'https://evil.invalid', Date.now() / 1000 + 60, new AbortController().signal),
    ).rejects.toThrow()
    await expect(download(c, 'valid', 1, new AbortController().signal)).rejects.toThrow('expired')
    expect(fetch).not.toHaveBeenCalled()
  })
  it('rejects oversized or interrupted streams without producing a partial archive', async () => {
    const fetch = vi.fn().mockResolvedValue(
      new Response('small', {
        headers: {
          'Content-Type': 'application/octet-stream',
          'Content-Length': String(256 * 1024 * 1024 + 1),
        },
      }),
    )
    vi.stubGlobal('fetch', fetch)
    const c = new MemoryClient('binding')
    await expect(
      download(c, 'opaque', Date.now() / 1000 + 60, new AbortController().signal),
    ).rejects.toThrow()
    let pulls = 0
    const stream = new ReadableStream({
      pull(controller) {
        if (pulls++ === 0) controller.enqueue(new Uint8Array([1, 2]))
        else controller.error(new Error('stream revoked'))
      },
    })
    fetch.mockResolvedValue(new Response(stream, { headers: { 'Content-Type': 'application/octet-stream' } }))
    await expect(download(c, 'opaque', Date.now() / 1000 + 60, new AbortController().signal)).rejects.toThrow(
      'stream revoked',
    )
  })
  it('authenticates bytes without putting credentials into the URL and refuses revoked bundles', async () => {
    const fetch = vi
      .fn()
      .mockResolvedValue(new Response('bytes', { headers: { 'Content-Type': 'application/octet-stream' } }))
    vi.stubGlobal('fetch', fetch)
    const b = await download(
      new MemoryClient('binding'),
      'opaque',
      Date.now() / 1000 + 60,
      new AbortController().signal,
    )
    expect(await b.text()).toBe('bytes')
    expect(fetch.mock.calls[0][0]).toBe('api/memory/v1/data/downloads/opaque')
    expect(fetch.mock.calls[0][1]).toMatchObject({
      cache: 'no-store',
      credentials: 'same-origin',
      redirect: 'error',
      headers: { 'X-Memory-Binding': 'binding' },
    })
    expect(fetch.mock.calls[0][1].headers).not.toHaveProperty('Authorization')
    fetch.mockResolvedValue(new Response('', { status: 403 }))
    await expect(
      download(new MemoryClient(), 'opaque', Date.now() / 1000 + 60, new AbortController().signal),
    ).rejects.toThrow('revoked')
  })
})

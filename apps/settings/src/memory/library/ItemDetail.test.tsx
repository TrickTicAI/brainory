import { fireEvent, render, screen } from '@testing-library/react'
import { expect, it, vi } from 'vitest'
import type { MemoryClient } from '../client'
import type { Capabilities, Detail } from '../types'
import { ItemDetail } from './ItemDetail'

const detail: Detail = {
  item: {
    id: 'mem_1', title: 'A rule', content: 'Rule text', summary: '', kind: 'semantic', status: 'active',
    confidence: 'high', sensitivity: 'normal', tags: [], pinned: false, scope: { type: 'global_user', id: 'me' },
    created_at: '2026-11-01T00:00:00Z', updated_at: '2026-11-01T00:00:00Z', revision: 3, is_latest: true,
    allowed_actions: ['edit', 'pin', 'archive', 'delete'],
  },
  sources: [],
  reviews: [],
  related_items: [{ id: 'mem_2', title: 'Related rule' }],
}

vi.mock('../resource', () => ({
  Failure: () => null,
  useResource: () => ({ data: detail, loading: false, refresh: () => {} }),
}))
vi.mock('../review/Evidence', () => ({ Evidence: () => <p>Evidence list</p> }))
vi.mock('../review/ScopePromotion', () => ({ ScopePromotion: () => null }))

it('shows the archive confirmation beside the buttons and focuses it', () => {
  const caps: Capabilities = {
    scope: {} as Capabilities['scope'],
    operations: ['PATCH /api/v1/memory/items/{item_id}'],
    fence: { policy_epochs: [1], permission_revision: 1, deletion_watermark: 0, mode: 'learn', paused: false },
    expires_at: Date.now() / 1000 + 3600,
  }
  const noop = () => {}
  render(
    <ItemDetail client={{} as MemoryClient} caps={caps} id="mem_1" historical={false} back={noop} open={noop}
      yourData={noop} invalidate={noop} saved={noop} />,
  )
  fireEvent.click(screen.getByRole('button', { name: 'Archive' }))
  const confirm = screen.getByRole('button', { name: 'Confirm archive' })
  expect(document.activeElement).toBe(confirm)
  const evidence = screen.getByText('Where it came from')
  expect(confirm.compareDocumentPosition(evidence) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
})

import { act, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ToastHost } from '../../ui/parts'
import { MemoryClient } from '../client'
import type { Capabilities } from '../types'
import { CandidateReview } from './CandidateReview'

afterEach(() => {
  vi.useRealTimers()
  vi.restoreAllMocks()
})

const FAMILY = '/api/v1/memory/candidates/{candidate_id}'
const caps = {
  scope: { read_only: false, capabilities: ['memory.manage_content'] },
  operations: ['promote', 'reject', 'defer'].map((action) => `POST ${FAMILY}/${action}`),
  expires_at: Date.now() / 1000 + 3600,
  fence: { policy_epochs: [1], permission_revision: 1, deletion_watermark: 0, mode: 'learn', paused: false },
  coverage_complete: false,
} as unknown as Capabilities
const detail = {
  candidate: {
    id: 'c', title: 'Billing tests run with cargo', content: 'cargo test -p billing', status: 'pending', kind: 'procedure',
    scope: { type: 'project', id: 'p' }, revision: 3, allowed_actions: ['promote', 'reject', 'defer'], created_at: '2026-10-14T10:00:00Z',
  },
  sources: [{ id: 's', type: 'session', source_id: 'session-1', created_at: '2026-10-14T10:00:00Z' }],
  reviews: [],
}

/** The review panel on its own, with the memory service answering in memory. */
async function open() {
  const client = new MemoryClient('binding')
  const sent: string[] = []
  vi.spyOn(client, 'request').mockImplementation(async (path, _signal, mutation) => {
    if (mutation) {
      sent.push(path)
      return { data: { ...detail, candidate: { ...detail.candidate, status: 'promoted', revision: 4 } }, revision: '4' } as never
    }
    return { data: detail } as never
  })
  // Own the resource's zero-delay load timer from the start. Finding a button
  // after a real timer fired can precede installation of its keyboard effect.
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  render(
    <ToastHost>
      <CandidateReview client={client} caps={caps} id="c" active back={() => {}} onStatus={() => {}} navigate={() => {}} openItem={() => {}} />
    </ToastHost>,
  )
  const wait = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms) })
  await wait(0)
  expect((screen.getByRole('button', { name: /^Keep/ }) as HTMLButtonElement).disabled).toBe(false)
  return { sent, wait }
}

describe('Review decisions by key', () => {
  it('waits eight seconds with Undo before sending, and Undo means nothing is sent', async () => {
    const { sent, wait } = await open()
    fireEvent.keyDown(window, { key: 'k' })
    const toast = screen.getByText(/Keeping “Billing tests run with cargo”/)
    expect(sent).toEqual([])
    fireEvent.click(within(toast.parentElement!).getByRole('button', { name: 'Undo' }))
    await wait(9000)
    expect(sent).toEqual([])

    fireEvent.keyDown(window, { key: 'R' })
    screen.getByText(/Rejecting “Billing tests run with cargo”/)
    await wait(7900)
    expect(sent).toEqual([])
    await wait(200)
    expect(sent).toEqual(['/candidates/c/reject'])
  })

  it('ignores keys typed into a field and keys with Ctrl', async () => {
    const { sent, wait } = await open()
    const field = document.createElement('input')
    document.body.append(field)
    fireEvent.keyDown(field, { key: 'k' })
    fireEvent.keyDown(window, { key: 'k', ctrlKey: true })
    await wait(9000)
    expect(sent).toEqual([])
    expect(screen.queryByText(/Keeping “/)).toBeNull()
    field.remove()
  })
})

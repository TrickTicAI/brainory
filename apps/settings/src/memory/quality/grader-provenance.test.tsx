import { afterEach, expect, it, vi } from 'vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { MemoryClient } from '../client'
import type { Capabilities } from '../types'
import { GraderAudit } from './GraderAudit'

const caps = (binding = 'synthetic-project') => ({ scope: { binding_id: binding, scope_type: 'project', read_only: true },
  operations: ['GET /api/v1/memory/quality/grader-audit'], expires_at: Date.now() / 1000 + 60 }) as Capabilities
const report = (n: number) => ({ sampling: 'Synthetic balanced sample; partial outcomes; cannot tell is allowed.',
  cases: Array.from({ length: n }, (_, i) => ({ id: `invented-${i}`, query: `Invented request ${i}`,
    memory: '<script>invented unsafe markup</script>', outcome: i ? 'Invented action completed' : null, owner_verdict: null })) })
const panel = (binding = 'synthetic-project') => <GraderAudit client={new MemoryClient(binding)} caps={caps(binding)} openItem={() => {}} navigate={() => {}} />
afterEach(() => { cleanup(); vi.unstubAllGlobals() })

it('renders 20 blinded examples and links attributed historical AI evidence without requiring owner grades', async () => {
  const fetcher = vi.fn().mockResolvedValue(new Response(JSON.stringify(report(20))))
  vi.stubGlobal('fetch', fetcher)
  const { container } = render(panel())
  await screen.findByText(/Synthetic balanced sample/)
  expect(container.querySelectorAll('details')).toHaveLength(20)
  expect(screen.getAllByText(/Not owner graded \(optional\)/)).toHaveLength(20)
  expect(screen.getByText(/Owner grading is optional/)).toBeTruthy()
  expect(screen.getByText(/Original machine verdicts were withheld/)).toBeTruthy()
  expect(screen.getByText(/AI assessments, not owner grades/)).toBeTruthy()
  expect(screen.getByText(/match to the samples below is unverified/)).toBeTruthy()
  const review = screen.getByRole('link', { name: /87 case IDs and AI assessments/ }) as HTMLAnchorElement
  expect(review.href).toMatch(/blob\/[a-f0-9]{40}\/docs\/ops\/ex-87-ai-sample-review-2026-10-30.md$/)
  expect(review.rel).toBe('noopener noreferrer')
  expect(screen.getByRole('link', { name: '240-case audit' })).toBeTruthy()
  fireEvent.click(screen.getAllByText(/Not owner graded/)[0])
  expect(screen.getByText('No outcome retained')).toBeTruthy()
  expect(container.querySelector('script')).toBeNull()
  for (const select of screen.getAllByLabelText('Your grade')) expect((select as HTMLSelectElement).value).toBe('')
  for (const button of screen.getAllByRole('button', { name: 'Save my grade' })) expect((button as HTMLButtonElement).disabled).toBe(true)
  expect(fetcher).toHaveBeenCalledTimes(1)
  const [url, options] = fetcher.mock.calls[0]
  expect(url).toBe('api/memory/v1/quality/grader-audit')
  expect(options.headers['X-Memory-Binding']).toBe('synthetic-project')
  expect(options.method).toBe('GET')
})

it.each([0, 7, 21])('handles %i samples without inventing or silently truncating evidence', async n => {
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue(new Response(JSON.stringify(report(n)))))
  const { container } = render(panel())
  await waitFor(() => expect(screen.queryByText('Loading review samples…')).toBeNull())
  expect(container.querySelectorAll('details')).toHaveLength(n > 20 ? 0 : n)
  if (!n) expect(screen.getByText(/No eligible samples/)).toBeTruthy()
  if (n > 20) expect(screen.getByRole('alert')).toBeTruthy()
})

it('clears old evidence on scope change and authorization loss', async () => {
  const fetcher = vi.fn()
    .mockResolvedValueOnce(new Response(JSON.stringify(report(7))))
    .mockResolvedValueOnce(new Response(JSON.stringify({ code: 'capability_denied' }), { status: 403 }))
  vi.stubGlobal('fetch', fetcher)
  const { container, rerender } = render(panel())
  await screen.findByText(/Synthetic balanced sample/)
  rerender(panel('other-project'))
  expect(container.querySelectorAll('details')).toHaveLength(0)
  await screen.findByRole('alert')
  expect(container.querySelectorAll('details')).toHaveLength(0)
  expect(fetcher.mock.calls[1][1].headers['X-Memory-Binding']).toBe('other-project')
})

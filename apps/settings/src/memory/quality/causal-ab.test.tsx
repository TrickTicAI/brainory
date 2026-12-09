import { afterEach, expect, it, vi } from 'vitest'
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { MemoryClient } from '../client'
import type { Capabilities } from '../types'
import { CausalAb } from './CausalAb'

const setting = { enabled: false, holdout_share: 0.1, revision: 1 }
const config = { ...setting, contract_version: 'memory.causal-ab/v1', account_default: { ...setting, enabled: true } }
const caps = (write = true) => ({ scope: { binding_id: 'project-one', scope_type: 'project', upstream_project_id: 'sample', read_only: !write },
  operations: ['GET', ...(write ? ['POST'] : [])].map(method => `${method} /api/v1/memory/quality/causal-ab`),
  fence: { policy_epochs: [1, 2, 3] }, expires_at: Date.now() / 1000 + 60 }) as Capabilities
function show(write = true) {
  const fetcher = vi.fn().mockResolvedValue(new Response(JSON.stringify(config)))
  // Each read consumes a response body once.
  fetcher.mockImplementation(async () => new Response(JSON.stringify(config)))
  vi.stubGlobal('fetch', fetcher)
  render(<CausalAb client={new MemoryClient('project-one')} caps={caps(write)} openItem={() => {}} navigate={() => {}} />)
  return fetcher
}
afterEach(() => { cleanup(); vi.unstubAllGlobals() })
it('shows separate project and account settings and saves the owner switch with its fence', async () => {
  const fetcher = show()
  const form = await screen.findByRole('form', { name: 'A/B test for sample' })
  expect(within(form).getByText(/Current status: Off/)).toBeTruthy()
  fireEvent.click(within(form).getByLabelText('Enable A/B test'))
  fireEvent.change(within(form).getByLabelText('Holdout share (%)'), { target: { value: '20' } })
  fireEvent.click(within(form).getByRole('button', { name: 'Save project A/B settings' }))
  await waitFor(() => expect(fetcher.mock.calls.some(([, options]) => options.method === 'POST')).toBe(true))
  const [, options] = fetcher.mock.calls.find(([, options]) => options.method === 'POST')!
  expect(JSON.parse(options.body)).toEqual({ enabled: true, holdout_share: 0.2, account_default: false })
  expect(options.headers['X-Memory-Binding']).toBe('project-one')
  expect(options.headers['X-Memory-Policy-Epochs']).toBe('[1,2,3]')
  expect(options.credentials).toBe('same-origin')
})
it('changes the account default explicitly and refuses out-of-range shares', async () => {
  const fetcher = show()
  const form = await screen.findByRole('form', { name: 'Account default for new projects' })
  const save = within(form).getByRole('button', { name: 'Save account default' }) as HTMLButtonElement
  fireEvent.change(within(form).getByLabelText('Holdout share (%)'), { target: { value: '51' } })
  expect(save.disabled).toBe(true)
  fireEvent.change(within(form).getByLabelText('Holdout share (%)'), { target: { value: '15' } })
  fireEvent.click(save)
  await waitFor(() => expect(fetcher.mock.calls.some(([, options]) => options.method === 'POST')).toBe(true))
  const [, options] = fetcher.mock.calls.find(([, options]) => options.method === 'POST')!
  expect(JSON.parse(options.body)).toEqual({ enabled: true, holdout_share: 0.15, account_default: true })
})
it('renders permission-limited access read-only', async () => {
  show(false)
  await screen.findByRole('form', { name: 'A/B test for sample' })
  for (const control of screen.getAllByRole('checkbox')) expect((control as HTMLInputElement).disabled).toBe(true)
  expect((screen.getByRole('button', { name: 'Save account default' }) as HTMLButtonElement).disabled).toBe(true)
})

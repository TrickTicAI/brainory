import { afterEach, expect, it, vi } from 'vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { MemoryClient } from '../client'
import type { Capabilities } from '../types'
import { GraderAudit } from './GraderAudit'

const path = '/quality/grader-audit'
const report = { sampling: 'Balanced synthetic samples', cases: [{ id:'case-one', query:'Repair database backups',
  memory:'Verify restore before deployment', outcome:'A disposable restore completed successfully', owner_verdict:null }] }
const caps = (write = true) => ({ scope:{binding_id:'project-one',scope_type:'project',read_only:!write},
  operations:[`GET /api/v1/memory${path}`, ...(write ? [`POST /api/v1/memory${path}/{id}`] : [])],
  fence:{policy_epochs:[1,2,3]}, expires_at:Date.now()/1000+60 }) as Capabilities
function show(write = true, value: unknown = report) {
  const fetcher = vi.fn().mockImplementation(async () => new Response(JSON.stringify(value)))
  vi.stubGlobal('fetch',fetcher)
  render(<GraderAudit client={new MemoryClient('project-one')} caps={caps(write)} openItem={() => {}} navigate={() => {}} />)
  return fetcher
}
afterEach(() => { cleanup(); vi.unstubAllGlobals() })
it('requires the owner to choose a grade and sends only that grade with its fence', async () => {
  const fetcher = show()
  await screen.findByText('Balanced synthetic samples')
  fireEvent.click(screen.getByText(/Not owner graded/))
  const save = screen.getByRole('button',{name:'Save my grade'}) as HTMLButtonElement
  expect(save.disabled).toBe(true)
  expect(fetcher.mock.calls.some(([,o]) => o.method === 'POST')).toBe(false)
  fireEvent.change(screen.getByLabelText('Your grade'),{target:{value:'unknown'}})
  fireEvent.click(save)
  await waitFor(() => expect(fetcher.mock.calls.some(([,o]) => o.method === 'POST')).toBe(true))
  const [url,options] = fetcher.mock.calls.find(([,o]) => o.method === 'POST')!
  expect(url).toContain('/quality/grader-audit/case-one')
  expect(JSON.parse(options.body)).toEqual({verdict:'unknown'})
  expect(options.headers['X-Memory-Policy-Epochs']).toBe('[1,2,3]')
})
it('keeps Read only samples ungraded and does not fabricate missing cases', async () => {
  show(false)
  await screen.findByText('Balanced synthetic samples')
  fireEvent.click(screen.getByText(/Not owner graded/))
  expect((screen.getByRole('button',{name:'Save my grade'}) as HTMLButtonElement).disabled).toBe(true)
  expect((screen.getByLabelText('Your grade') as HTMLSelectElement).disabled).toBe(true)
})
it('rejects malformed owner verdicts', async () => {
  show(true,{...report,cases:[{...report.cases[0],owner_verdict:'invented'}]})
  await waitFor(() => expect(screen.queryByText('Loading review samples…')).toBeNull())
  expect(screen.queryByText(/Not owner graded/)).toBeNull()
  expect(screen.queryByText(report.cases[0].memory)).toBeNull()
})

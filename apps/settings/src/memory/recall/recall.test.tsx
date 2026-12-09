import { describe, expect, it, vi } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryClient } from '../client'
import type { Capabilities } from '../types'
import { preview, validInput, validRecall } from './client'
import { Results } from './Results'
import type { RecallInput, RecallResult } from './types'
const input: RecallInput = {
  query: 'Synthetic private question',
  limit: 20,
  token_budget: 8000,
  as_of: '',
  workspace_id: '',
}
const result: RecallResult = {
  query: input.query,
  items: [],
  rejected: [],
  relevance_threshold: 0.35,
  retriever_mode: 'lexical',
  semantic_available: false,
}
const caps = {
  scope: { scope_type: 'project', upstream_project_id: 'project-a' },
  fence: { policy_epochs: [1], mode: 'read_only', paused: true },
} as Capabilities
describe('retrieval-only recall', () => {
  it('rejects invalid and excessive budgets', () => {
    expect(validInput(input)).toBe(true)
    for (const bad of [
      { limit: 51 },
      { limit: 1.5 },
      { token_budget: 16001 },
      { token_budget: 0 },
      { query: '' },
      { as_of: 'invalid' },
      { relevance_threshold: 2 },
    ])
      expect(validInput({ ...input, ...bad })).toBe(false)
  })
  it('sends scoped question only in body and tags test purpose without enabling paid reranking', async () => {
    const client = new MemoryClient('binding-a')
    const request = vi.spyOn(client, 'request').mockResolvedValue({ data: result, status: 200 })
    await preview(client, caps, input, new AbortController().signal)
    expect(request.mock.calls[0][0]).toBe('/recall-preview')
    expect(request.mock.calls[0][2]?.body).toMatchObject({
      query: input.query,
      purpose: 'recall_test',
      scopes: [{ type: 'project', id: 'project-a' }],
      rerank: { enabled: false },
    })
  })
  it('Off blocks dispatch while Read only permits retrieval', async () => {
    const client = new MemoryClient('binding-a'),
      request = vi.spyOn(client, 'request')
    await expect(
      preview(
        client,
        { ...caps, fence: { ...caps.fence!, mode: 'off' } },
        input,
        new AbortController().signal,
      ),
    ).rejects.toThrow()
    expect(request).not.toHaveBeenCalled()
  })
  it('rejects incompatible response and renders honest absence/degradation', () => {
    expect(validRecall({ ...result, items: Array(51).fill({ id: 'x', title: 'x' }) })).toBe(false)
    expect(validRecall(result)).toBe(true)
    const html = renderToStaticMarkup(<Results result={result} openItem={() => {}} />)
    expect(html).toContain('Nothing would be injected')
    // Degraded search, missing provenance and missing explanations are each said, never filled in.
    expect(html).toContain('meaning search unavailable')
    expect(html).toContain('Retrieval not reported')
    expect(html).toContain('No other explanation was given')
  })
})

import { MemoryError, type MemoryClient } from '../client'
import type { Capabilities } from '../types'
import type { RecallInput, RecallResult } from './types'
export function validRecall(result: RecallResult): boolean {
  return Boolean(
    result &&
      Array.isArray(result.items) &&
      Array.isArray(result.rejected) &&
      result.items.length <= 50 &&
      result.rejected.length <= 200 &&
      [...result.items, ...result.rejected].every(
        (i) => i && typeof i.id === 'string' && typeof i.title === 'string',
      ) &&
      typeof result.relevance_threshold === 'number' &&
      typeof result.retriever_mode === 'string' &&
      typeof result.semantic_available === 'boolean' &&
      (!result.omissions || (Array.isArray(result.omissions) && result.omissions.length <= 200)),
  )
}
export function validInput(input: RecallInput) {
  return Boolean(
    input.query.trim() &&
      input.query.length <= 8000 &&
      Number.isInteger(input.limit) &&
      input.limit >= 1 &&
      input.limit <= 50 &&
      Number.isInteger(input.token_budget) &&
      input.token_budget >= 1 &&
      input.token_budget <= 16000 &&
      (!input.as_of || Number.isFinite(Date.parse(input.as_of))) &&
      (input.relevance_threshold === undefined ||
        (Number.isFinite(input.relevance_threshold) &&
          input.relevance_threshold >= 0 &&
          input.relevance_threshold <= 1)),
  )
}
export async function preview(
  client: MemoryClient,
  caps: Capabilities,
  input: RecallInput,
  signal: AbortSignal,
) {
  if (!validInput(input) || !caps.fence || caps.fence.mode === 'off') throw new MemoryError('policy_denied')
  const result = (
    await client.request<RecallResult>('/recall-preview', signal, {
      readOnly: true,
      method: 'POST',
      path: '/recall-preview',
      key: crypto.randomUUID(),
      fence: caps.fence,
      body: {
        ...input,
        as_of: input.as_of ? new Date(input.as_of).toISOString() : undefined,
        workspace_id: input.workspace_id || undefined,
        purpose: 'recall_test',
        scopes: [{ type: caps.scope.scope_type, id: caps.scope.upstream_project_id }],
        rerank: { enabled: false },
      },
    })
  ).data
  if (!validRecall(result)) throw new MemoryError('upstream_invalid_response')
  return result
}

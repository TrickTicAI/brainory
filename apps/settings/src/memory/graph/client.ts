import { MemoryError, type MemoryClient } from '../client'
import type { Entity, GraphData, GraphFilters, GraphPage } from './types'
export const NODE_LIMIT = 300,
  EDGE_LIMIT = 600,
  PAGE_LIMIT = 100
export const validEntity = (e: Entity) =>
  e &&
  typeof e.id === 'string' &&
  typeof e.canonical_name === 'string' &&
  typeof e.kind === 'string' &&
  typeof e.scope_id === 'string'
export function validateGraph(data: GraphPage): GraphPage {
  if (!data || !Array.isArray(data.entities)) throw new MemoryError('upstream_invalid_response')
  const entities = data.focus ? [data.focus, ...data.entities] : data.entities
  if (
    !Array.isArray(data?.entities) ||
    entities.length > PAGE_LIMIT ||
    !entities.every(validEntity) ||
    !data.page ||
    (data.page.has_more && !data.page.next_cursor) ||
    (data.edges &&
      (!Array.isArray(data.edges) ||
        data.edges.length > 200 ||
        !data.edges.every(
          (e) =>
            e &&
            typeof e.id === 'string' &&
            typeof e.source_entity_id === 'string' &&
            typeof e.target_entity_id === 'string' &&
            typeof e.relation_kind === 'string',
        )))
  )
    throw new MemoryError('upstream_invalid_response')
  return data
}
export async function graphPage(
  client: MemoryClient,
  filters: GraphFilters,
  signal: AbortSignal,
  cursor?: string,
  root?: string,
) {
  const query = new URLSearchParams({
    limit: root ? '49' : String(PAGE_LIMIT),
    node_limit: '100',
    edge_limit: '200',
  })
  for (const [key, value] of Object.entries(filters)) if (value) query.set(key, value)
  if (root) query.set('max_depth', '1')
  // At depth one, 49 edges have at most 98 endpoints plus the focus.
  if (root) query.set('focus_entity_id', root)
  if (cursor) query.set('cursor', cursor)
  return validateGraph(
    (await client.request<GraphPage>(`/graph/${root ? 'neighborhood' : 'entities'}?${query}`, signal)).data,
  )
}
export function mergeGraph(old: GraphData, page: GraphPage): GraphData {
  const all = [
    ...new Map(
      [...old.entities, ...(page.focus ? [page.focus] : []), ...page.entities].map((e) => [e.id, e]),
    ).values(),
  ]
  const entities = all.slice(0, NODE_LIMIT),
    ids = new Set(entities.map((e) => e.id))
  const edges = [...new Map([...old.edges, ...(page.edges ?? [])].map((e) => [e.id, e])).values()].filter(
    (e) => ids.has(e.source_entity_id) && ids.has(e.target_entity_id),
  )
  return {
    entities,
    edges: edges.slice(0, EDGE_LIMIT),
    capped: old.capped || Boolean(page.limited) || all.length > NODE_LIMIT || edges.length > EDGE_LIMIT,
  }
}
export function mergeSurvivor(data: unknown, expected: string): string | undefined {
  if (!data || typeof data !== 'object') return
  const result = data as { id?: unknown; entity?: { id?: unknown } }
  const id = result.entity?.id ?? result.id
  return id === expected ? expected : undefined
}

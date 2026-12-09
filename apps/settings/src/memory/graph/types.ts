export interface Entity {
  id: string
  canonical_name: string
  kind: string
  scope_type: string
  scope_id: string
  item_count: number
  revision?: string | number
  allowed_actions?: string[]
  updated_at?: string
  workspace_id?: string | null
  observation_id?: string | null
}
export interface Edge {
  id: string
  source_entity_id: string
  target_entity_id: string
  relation_kind: string
  confidence: string
  valid_from: string
  valid_until?: string | null
  evidence_memory_item_id?: string | null
  evidence_memory_candidate_id?: string | null
  provenance?: { quote?: string; association?: string }
}
export interface GraphPage {
  entities: Entity[]
  edges?: Edge[]
  focus?: Entity
  total_entities?: number
  total_edges?: number
  page: { has_more: boolean; next_cursor: string | null }
  stale?: boolean
  limited?: boolean
}
export interface ClusterPage {
  clusters: {
    scope_type: string
    scope_id: string
    kind: string
    entity_count: number
    count_scope?: 'loaded_page' | 'authorized_scope'
    top_members: Entity[]
  }[]
  page: GraphPage['page']
}
export interface GraphFilters {
  search: string
  kind: string
  workspace_id: string
  observation_id?: string
}
export interface GraphData {
  entities: Entity[]
  edges: Edge[]
  capped: boolean
}
export const emptyGraph: GraphData = { entities: [], edges: [], capped: false }

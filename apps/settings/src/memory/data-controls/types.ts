import type { Versioned } from '../settings/operations'
export interface Selector {
  kind: 'scope' | 'source' | 'item'
  ids: string[]
}
export interface Preview extends Versioned {
  id: string
  operation: 'export' | 'erase'
  digest: string
  expires_at: number
  selector: Selector
  complete: boolean
  families: { family: string; count: number; disposition: string }[]
  shared_records: string
  backup_retention: string
  managed_copies: string
  external_copies: string
  model_artifacts: string
}
export interface DataJob extends Versioned {
  id: string
  operation: 'export' | 'erase'
  state: string
  updated_at: string
  progress: { family: string; state: string; completed: number; total: number | null }[]
  active_store: string
  backup_retention: string
  managed_copies: string
  external_copies: string
  model_artifacts: string
  download_expires_at?: number
  download_revoked?: boolean
}
export function selector(kind: Selector['kind'], input: string): Selector | undefined {
  const ids = kind === 'scope' ? [] : [...new Set(input.split(/[\s,]+/).filter(Boolean))]
  return ids.length <= 100 &&
    (kind === 'scope' || ids.length > 0) &&
    ids.every((id) => /^[a-zA-Z0-9_-]{1,128}$/.test(id))
    ? { kind, ids }
    : undefined
}
export function validPreview(p: Preview, operation: string, selected: Selector) {
  return Boolean(
    p &&
      p.operation === operation &&
      /^[a-zA-Z0-9_-]{1,128}$/.test(p.id) &&
      typeof p.digest === 'string' &&
      p.digest.length > 0 &&
      p.revision !== undefined &&
      Number.isFinite(p.expires_at) &&
      p.expires_at <= Date.now() / 1000 + 600 &&
      typeof p.complete === 'boolean' &&
      p.selector?.kind === selected.kind &&
      JSON.stringify(p.selector.ids) === JSON.stringify(selected.ids) &&
      Array.isArray(p.families) &&
      p.families.length <= 32 &&
      p.families.every(
        (f) =>
          typeof f.family === 'string' &&
          Number.isInteger(f.count) &&
          f.count >= 0 &&
          typeof f.disposition === 'string',
      ) &&
      [p.shared_records, p.backup_retention, p.managed_copies, p.external_copies, p.model_artifacts].every(
        (v) => typeof v === 'string',
      ),
  )
}
export function validJob(j: DataJob) {
  return Boolean(
    j &&
      /^[a-zA-Z0-9_-]{1,128}$/.test(j.id) &&
      ['export', 'erase'].includes(j.operation) &&
      typeof j.state === 'string' &&
      Array.isArray(j.progress) &&
      j.progress.length <= 32 &&
      j.progress.every(
        (p) => typeof p.family === 'string' && typeof p.state === 'string' && Number.isFinite(p.completed),
      ) &&
      [j.active_store, j.backup_retention, j.managed_copies, j.external_copies, j.model_artifacts].every(
        (v) => typeof v === 'string',
      ),
  )
}

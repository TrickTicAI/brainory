import { describe, expect, it } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import { ReferenceEvidence, ReferenceRefreshReceipt } from './References'
import { validReferenceStatus, validReferencePage, type ReferenceStatus } from './references'
const main = 'a'.repeat(40), board = 'b'.repeat(40)
const status: ReferenceStatus = {
  schema: 'ade.memory.reference.v1', freshness: 'stale', workspace_applicability: 'unverified', refresh_available: true,
  identity: { repository_id: 'repo', repository: 'fixture/repo', main_ref: 'refs/heads/main', board_ref: 'refs/heads/board' },
  indexed_commits: { main, board }, observed_commits: { main, board: 'c'.repeat(40) }, source_revision: 1,
  snapshot_revision: 2, snapshot_id: 'snapshot', indexed_at: null,
  sections: [{ kind: 'history', status: 'partial', error: 'partial_source_coverage', row_count: 1, edge_count: 1 }],
  coverage: ['run_history_unavailable', 'bounded_git_history'],
}
describe('reference provenance', () => {
  it('reports original retry receipt states without calling failed or completed work queued', () => {
    for (const state of ['queued', 'running', 'succeeded', 'failed', 'cancelled']) {
      const html = renderToStaticMarkup(<ReferenceRefreshReceipt data={{ state }} />)
      expect(html).toContain(state === 'succeeded' ? 'job succeeded' : `Refresh ${state}`)
      if (state !== 'queued') expect(html).not.toContain('Refresh queued')
    }
    expect(renderToStaticMarkup(<ReferenceRefreshReceipt data={{ state: 'invented' }} />)).toContain('job state is unavailable')
  })
  it('shows independent main/board revisions, partial coverage and unverified workspace applicability', () => {
    const html = renderToStaticMarkup(<ReferenceEvidence status={status} />)
    for (const text of [main, board, 'c'.repeat(40), 'Stale source evidence', 'unverified', 'history: partial', 'Original Git and board records']) expect(html).toContain(text)
    expect(validReferenceStatus(status, 'repo')).toBe(true)
    expect(validReferenceStatus(status, 'other')).toBe(false)
    expect(validReferenceStatus({ ...status, freshness: 'invented' as 'fresh' }, 'repo')).toBe(false)
    expect(validReferenceStatus({ ...status, sections: [{ ...status.sections[0], row_count: -1 }] }, 'repo')).toBe(false)
  })
  it('rejects wrong snapshot, mixed commit pages and unsafe source paths', () => {
    const entry = { id: 'row', title: 'Fixture', summary: 'Synthetic summary', index_kind: 'decisions', source_kind: 'decision', source_ref: 'ADR 001', source_revision: main, derived_from_commit: main, summary_provenance: 'deterministic_source', anchor: { path: 'docs/decisions/001.md', line_start: 1, line_end: 2 } }
    const page = { entries: [entry], snapshot_id: 'snapshot', snapshot_revision: 2, next_cursor: null }
    expect(validReferencePage(page, status)).toBe(true)
    expect(validReferencePage({ ...page, snapshot_revision: 3 }, status)).toBe(false)
    expect(validReferencePage({ ...page, entries: [{ ...entry, derived_from_commit: board }] }, status)).toBe(false)
    expect(validReferencePage({ ...page, entries: [{ ...entry, anchor: { ...entry.anchor, path: '../private' } }] }, status)).toBe(false)
    expect(validReferencePage({ ...page, entries: Array(51).fill(entry) }, status)).toBe(false)
    expect(validReferencePage({ ...page, entries: [{ ...entry, index_kind: 'board', source_revision: main }] }, status)).toBe(false)
    for (const path of ['a\\private', 'a:b', 'a//b', 'a\nprivate']) expect(validReferencePage({ ...page, entries: [{ ...entry, anchor: { ...entry.anchor, path } }] }, status)).toBe(false)
  })
})

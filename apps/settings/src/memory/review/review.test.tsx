import { describe, expect, it, vi, afterEach } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryClient } from '../client'
import type { Capabilities, Item } from '../types'
import {
  approvalAction,
  canDecide,
  ownerReason,
  terminal,
  validApproval,
  candidateDetail,
  reviewList,
  snapshotCandidate,
  snapshotSources,
  sameApplicability,
} from './client'
import { Evidence } from './Evidence'
import type { Approval, Candidate } from './types'
afterEach(() => vi.unstubAllGlobals())
const candidate = {
  id: 'c',
  title: 'Proposal',
  content: 'Evidence',
  status: 'pending',
  scope: { type: 'project', id: 'p' },
  revision: 1,
  allowed_actions: ['promote'],
} as Candidate
const approval = {
  requesting_agent_label: 'Agent',
  requesting_agent_token_id: 'executor',
  requested_at: '2026-01-01',
  fencing_token: 1,
  id: 'a',
  status: 'pending',
  batch_digest: 'digest',
  expires_at: '2099-01-01T00:00:00Z',
  candidate_count: 1,
  candidates: [
    {
      candidate_id: 'c',
      snapshot_digest: 'snapshot',
      low_quality: false,
      snapshot: { candidate, sources: [] },
    },
  ],
  delegation: {
    id: 'delegation',
    action: 'memory.promote',
    approved_by_user_id: 'owner',
    approval_channel: 'owner_session',
    status: 'active',
    batch_digest: 'digest',
    expires_at: '2099-01-01T00:00:00Z',
  },
} as Approval
const caps = {
  scope: { read_only: false, capabilities: ['memory.manage_content'] },
  expires_at: Date.now() / 1000 + 60,
  fence: {},
  operations: ['POST /api/v1/memory/candidates/{candidate_id}/promote'],
} as Capabilities
describe('review authority boundaries', () => {
  it('never infers write authority from inspection, status or a delegate request', () => {
    expect(canDecide(caps, candidate, 'candidates', 'promote')).toBe(true)
    expect(canDecide(caps, { ...candidate, revision: undefined }, 'candidates', 'promote')).toBe(false)
    expect(canDecide(caps, { ...candidate, allowed_actions: [] }, 'candidates', 'promote')).toBe(false)
    expect(
      canDecide({ ...caps, scope: { ...caps.scope, read_only: true } }, candidate, 'candidates', 'promote'),
    ).toBe(false)
    expect(canDecide({ ...caps, expires_at: 1 }, candidate, 'candidates', 'promote')).toBe(false)
  })
  it('never treats owner management or an exact-batch approval as an executor grant', () => {
    const executorCaps = { ...caps, operations: ['POST /api/v1/memory/review-requests/{request_id}/execute'] }
    const a = { revision: 1, allowed_actions: ['execute'] }
    expect(canDecide(executorCaps, a, 'review-requests', 'execute')).toBe(false)
    expect(
      canDecide(
        { ...executorCaps, scope: { ...caps.scope, capabilities: ['memory.execute_promotion'] } },
        a,
        'review-requests',
        'execute',
      ),
    ).toBe(true)
  })
  it('cannot use duplicate merge to broaden workspace applicability', () => {
    const c = { ...candidate, applicability: { kind: 'workspace', workspace_id: 'a', provenance: 'verified' } }
    const target = { ...c, pinned: false, tags: [] } as Item
    expect(sameApplicability(c, target)).toBe(true)
    expect(sameApplicability(c, { ...target, applicability: { ...c.applicability, workspace_id: 'b' } })).toBe(
      false,
    )
    expect(sameApplicability(c, { ...target, applicability: { kind: 'project', provenance: 'verified' } })).toBe(
      false,
    )
    expect(sameApplicability(candidate, target)).toBe(false)
  })
  it('keeps terminal narration out of actionable rows and preserves owner-required corrections', () => {
    expect(terminal(candidate)).toBe(false)
    expect(terminal({ ...candidate, status: 'deferred' })).toBe(false)
    expect(
      terminal({
        ...candidate,
        metadata: {
          queue_disposition: { terminal: true, reason: 'narration' },
        },
      }),
    ).toBe(true)
    for (const status of ['promoted', 'merged', 'rejected']) expect(terminal({ ...candidate, status })).toBe(true)
    expect(ownerReason({ ...candidate, owner_escalation_class: 'conflict' })).toBe('conflict')
    expect(
      ownerReason({
        ...candidate,
        metadata: { promotion_policy: 'owner_review_only' },
      }),
    ).toBeTruthy()
  })
  it('rejects malformed, duplicate and incomplete frozen batch snapshots', () => {
    expect(validApproval(approval)).toBe(true)
    expect(validApproval({ ...approval, candidate_count: 2 })).toBe(false)
    expect(
      validApproval({
        ...approval,
        candidate_count: 2,
        candidates: [approval.candidates[0], approval.candidates[0]],
      }),
    ).toBe(false)
    expect(validApproval({ ...approval, candidates: [] })).toBe(false)
    expect(validApproval({ ...approval, batch_digest: '' })).toBe(false)
  })
  it('preserves flattened Metrix snapshot scope and source provenance without changing digest material', () => {
    const raw = { ...candidate, scope: undefined, scope_type: 'project', scope_id: 'source-project' }
    delete raw.scope
    const entry = {
      ...approval.candidates[0],
      snapshot: {
        candidate: raw,
        sources: [{ id: 's', source_type: 'document', source_id: 'upstream-source', created_at: 'today' }],
      },
    }
    expect(snapshotCandidate(entry).scope).toEqual({ type: 'project', id: 'source-project' })
    expect(snapshotSources(entry)[0].type).toBe('document')
    expect(entry.snapshot.candidate).not.toHaveProperty('scope')
    expect(validApproval({ ...approval, candidates: [entry] })).toBe(true)
  })
  it('requires exact active delegation, expiry and correct transitions for execution', () => {
    expect(approvalAction(approval, 'approve')).toBe(true)
    expect(approvalAction(approval, 'execute')).toBe(false)
    const approved = { ...approval, status: 'approved' as const }
    expect(approvalAction(approved, 'execute')).toBe(true)
    expect(
      approvalAction(
        {
          ...approved,
          delegation: { ...approved.delegation!, batch_digest: 'drift' },
        },
        'execute',
      ),
    ).toBe(false)
    expect(approvalAction({ ...approved, expires_at: '2000-01-01T00:00:00Z' }, 'execute')).toBe(false)
    for (const status of ['revoked', 'expired', 'executed', 'stale', 'rejected'] as const) {
      for (const action of ['approve', 'reject', 'revoke', 'execute'])
        expect(approvalAction({ ...approved, status }, action)).toBe(false)
    }
  })
  it('lists the queue by status only, and searches the loaded page itself', async () => {
    // The service's review queue takes no search text and refuses a request that carries one.
    const other = { ...candidate, id: 'other', title: 'Unrelated', content: 'Nothing in common', summary: '' }
    const fetcher = vi.fn(async (_address: string) => new Response(JSON.stringify({ items: [candidate, other] })))
    vi.stubGlobal('fetch', fetcher)
    const signal = new AbortController().signal
    const all = await reviewList(new MemoryClient('a'), false, 'pending', '', undefined, 0, signal)
    expect(all.items).toHaveLength(2)
    const address = String(fetcher.mock.calls[0][0])
    expect(address).toBe('api/memory/v1/candidates?limit=50&status=pending')
    const found = await reviewList(new MemoryClient('a'), false, 'pending', '  UNRELATED ', undefined, 0, signal)
    expect(found.items.map((item) => item.id)).toEqual(['other'])
    expect(String(fetcher.mock.calls[1][0])).not.toContain('query')
    const none = await reviewList(new MemoryClient('a'), false, 'pending', 'no such words', undefined, 0, signal)
    expect(none.items).toEqual([])
  })
  it('rejects a mismatched candidate response rather than showing another object', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue(new Response(JSON.stringify({ candidate, sources: [], reviews: [] }))),
    )
    await expect(
      candidateDetail(new MemoryClient(), 'other', new AbortController().signal),
    ).rejects.toMatchObject({ code: 'upstream_invalid_response' })
  })
  it('renders untrusted evidence as text with explicit unavailable references', () => {
    const html = renderToStaticMarkup(
      <Evidence
        sources={[
          {
            id: 's',
            type: 'document',
            source_id: 'source',
            evidence_note: '<script>approve()</script>',
            created_at: 'today',
          },
        ]}
        reviews={[]}
      />,
    )
    expect(html).toContain('&lt;script&gt;')
    expect(html).toContain('Source reference unavailable')
    expect(html).not.toContain('<script>')
  })
})

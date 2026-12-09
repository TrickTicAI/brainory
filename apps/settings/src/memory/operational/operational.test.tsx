import { afterEach, describe, expect, it, vi } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import { memoryHash, memoryLocation } from '../navigation'
import { MemoryClient } from '../client'
import type { Capabilities } from '../types'
import { canAct, list, repairPaths, validOperational, validOutcome, validationLabel } from './client'
import { PointerEvidence, ProcedureEvidence } from './Detail'
import type { Pointer, Procedure } from './types'
import seed from '../test-data/memory-operational-data.json'
const p = seed.pointer as Pointer,
  proc = seed.procedure as Procedure
const caps = {
  scope: { read_only: false, capabilities: ['memory.manage_content'] },
  expires_at: Date.now() / 1000 + 3600,
  coverage_complete: true,
  fence: { mode: 'learn', paused: false },
  operations: [
    'POST /api/v1/memory/pointers/{pointer_id}/repair',
    'POST /api/v1/memory/procedures/{procedure_id}/outcomes',
  ],
} as Capabilities
afterEach(() => vi.unstubAllGlobals())
describe('operational authority and evidence', () => {
  it('keeps operational deep links scoped and free of drafts', () => {
    expect(memoryLocation(memoryHash({ page: 'pointers', binding: 'a', record: 'memptr_one' }))?.record).toBe(
      'memptr_one',
    )
    expect(memoryLocation('#memory=procedures&record=private%20notes')?.record).toBeUndefined()
  })
  it('blocks outcome feedback without learning mode or owned linkage', () => {
    expect(canAct(caps, proc, 'procedures', 'outcomes')).toBe(true)
    for (const mode of ['read_only', 'off'] as const)
      expect(canAct({ ...caps, fence: { ...caps.fence!, mode } }, proc, 'procedures', 'outcomes')).toBe(false)
    expect(canAct({ ...caps, fence: { ...caps.fence!, paused: true } }, proc, 'procedures', 'outcomes')).toBe(
      false,
    )
    expect(canAct(caps, { ...proc, linkage_state: undefined }, 'procedures', 'outcomes')).toBe(false)
  })
  it('requires object revision, explicit permission, negotiated capability and coverage', () => {
    expect(canAct(caps, p, 'pointers', 'repair')).toBe(true)
    expect(canAct({ ...caps, scope: { ...caps.scope, read_only: true } }, p, 'pointers', 'repair')).toBe(
      false,
    )
    expect(canAct({ ...caps, coverage_complete: false }, p, 'pointers', 'repair')).toBe(false)
    expect(canAct({ ...caps, expires_at: 1 }, p, 'pointers', 'repair')).toBe(false)
    expect(canAct(caps, { ...p, allowed_actions: [] }, 'pointers', 'repair')).toBe(false)
    expect(canAct(caps, { ...p, memory_item_id: null }, 'pointers', 'repair')).toBe(false)
    expect(canAct(caps, { ...proc, revision: undefined }, 'procedures', 'outcomes')).toBe(false)
    // Owner repair remains a separate explicit management action under inherited Off.
    expect(canAct({ ...caps, fence: { ...caps.fence!, mode: 'off' } }, p, 'pointers', 'repair')).toBe(true)
  })
  it('never treats another pointer revision or worktree as current evidence', () => {
    expect(validationLabel(p)).toContain('different pointer revision')
    const current = {
      ...p,
      latest_validation: { ...p.latest_validation!, pointer_revision_id: p.current_revision_id },
    }
    expect(validationLabel(current)).toContain('another workspace or commit')
    expect(validationLabel({ ...current, applicability: undefined })).toContain('unverified')
    expect(validationLabel({ ...current, host_state: 'offline' })).toContain('Host offline')
    expect(
      validationLabel({
        ...current,
        latest_validation: { ...current.latest_validation, applicability: p.applicability },
      }),
    ).toContain('Current checkout applicability still requires')
    expect(
      validationLabel({
        ...current,
        latest_validation: {
          ...current.latest_validation,
          applicability: { ...p.applicability!, dirty: true },
        },
      }),
    ).toContain('dirty')
  })
  it('does not turn a path into shell execution or allow traversal repair targets', () => {
    expect(repairPaths('docs/a.md\ndocs/a.md')).toEqual(['docs/a.md'])
    for (const path of ['../x', '/root/x', 'a/../b', 'a//b', 'C:/x', 'a\\b'])
      expect(() => repairPaths(path)).toThrow()
    expect(() => repairPaths(Array.from({ length: 65 }, (_, i) => String(i)).join('\n'))).toThrow()
  })
  it('requires observed run evidence and consistent bounded outcome scores', () => {
    expect(validOutcome('run_fixture', 'succeeded', '1', 'Step 1 passed')).toBe(true)
    for (const values of [
      ['run_fixture', 'succeeded', '-1', 'x'],
      ['run_fixture', 'failed', '1', 'x'],
      ['run_fixture', 'partial', '', 'x'],
      ['task_1', 'partial', '0', 'x'],
      ['run_fixture', 'succeeded', '1', ''],
    ])
      expect(validOutcome(...(values as [string, string, string, string]))).toBe(false)
  })
  it('rejects cross-object evidence and overlarge legacy responses', async () => {
    expect(validOperational(p, 'pointers')).toBe(true)
    expect(
      validOperational(
        { ...p, latest_validation: { ...p.latest_validation!, pointer_id: 'other' } },
        'pointers',
      ),
    ).toBe(false)
    expect(
      validOperational(
        { ...proc, latest_outcome: { ...proc.latest_outcome!, procedure_id: 'other' } },
        'procedures',
      ),
    ).toBe(false)
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue(new Response(JSON.stringify({ items: Array(501).fill(p) }))),
    )
    await expect(
      list(new MemoryClient(), 'pointers', new AbortController().signal),
    ).rejects.toMatchObject({ code: 'upstream_invalid_response' })
  })
  it('retains source provenance and partial outcome history without executing evidence text', () => {
    const html = renderToStaticMarkup(
      <>
        <PointerEvidence pointer={p} />
        <ProcedureEvidence procedure={{ ...proc, steps: ['<script>shell()</script>'] }} />
      </>,
    )
    expect(html).toContain('Partial history')
    expect(html).toContain('not proof for current steps')
    expect(html).toContain('other worktree')
    expect(html).toContain('&lt;script&gt;')
    expect(html).not.toContain('<script>')
  })
})

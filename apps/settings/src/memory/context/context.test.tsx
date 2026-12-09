import { describe, expect, it } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import { PackEvidence, WorkspaceControls, DeliveryEvidence } from './Context'
import { rate, validPack, type Pack } from './types'
import seed from '../test-data/memory-operational-data.json'
const pack = seed.pack as Pack
describe('context source evidence', () => {
  it('distinguishes stale/wrong revision and missing adapters from fresh evidence', () => {
    expect(validPack(pack)).toBe(true)
    const html = renderToStaticMarkup(<PackEvidence pack={pack} commit="commit-a" openItem={() => {}} />)
    expect(html).toContain('Wrong revision')
    expect(html).toContain('source-rev-1')
    expect(html).toContain('source adapter did not report')
    expect(html).toContain('budget truncated')
    expect(
      renderToStaticMarkup(
        <PackEvidence
          pack={{
            ...pack,
            reference_snapshot: {
              repository: 'p',
              freshness_state: 'unavailable',
            },
          }}
          commit="commit-a"
          openItem={() => {}}
        />,
      ),
    ).toContain('no current source evidence')
  })
  it('rejects malformed and unbounded packs', () => {
    expect(
      validPack({
        ...pack,
        sections: {
          code_anchors: {
            status: 'complete',
            entries: Array(257).fill(pack.sections.code_anchors!.entries[0]),
          },
        },
      }),
    ).toBe(false)
    expect(validPack({ ...pack, warnings: [{} as string] })).toBe(false)
  })
  it('does not present absent telemetry as zero or success and labels low samples', () => {
    expect(rate(null, 12)).toContain('Unavailable')
    expect(rate(1, 0)).toContain('Unavailable')
    expect(rate(1, 2)).toContain('low sample')
    expect(rate(0, 12)).toBe('0%')
    expect(rate(1, 12)).toBe('100%')
  })
})

it('workspace controls distinguish attestation and deliberate experimental inclusion', () => {
  const html = renderToStaticMarkup(
    <WorkspaceControls
      items={[
        {
          source_id: 's',
          observation_id: 'o',
          session_id: 'session-1',
          agent: 'codex',
          branch_ref: 'agent/work',
        },
      ]}
      value="s"
      onChange={() => {}}
      experimental={false}
      onExperimental={() => {}}
      experimentalAllowed={false}
      disabled={false}
    />,
  )
  expect(html).toContain('Workspace context')
  expect(html).toContain('no verified workspace')
  expect(html).toContain('agent/work')
  expect(html).toContain('Include authorized experimental workspaces')
  expect(html).toContain('type="checkbox" disabled=""')
  expect(html).toContain('merging a branch does not promote')
})

it('shows only recorded task-ready evidence and does not infer injection from a composed pack', () => {
  expect(renderToStaticMarkup(<DeliveryEvidence deliveries={[]} />)).toContain('not injection evidence')
  const receipt = { receipt_id: 'receipt', surface: 'managed_launch', sequence: 3, created_at: '2026-10-03' }
  expect(renderToStaticMarkup(<DeliveryEvidence deliveries={[receipt]} />)).toContain(
    'Task readiness is unverified',
  )
  expect(
    renderToStaticMarkup(
      <DeliveryEvidence
        deliveries={[{ ...receipt, task_ready: { metric_version: 'task-ready/v1', eligible: true } }]}
      />,
    ),
  ).toContain('Observed delivery before first mutation')
})

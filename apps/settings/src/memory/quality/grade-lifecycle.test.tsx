import { render, screen } from '@testing-library/react'
import { expect, it } from 'vitest'
import { gradeDays, GradeLifecycle } from './GradeLifecycle'
it('keeps unknown, failed and unavailable independent review separate', () => {
  const days = gradeDays([{ contract: 'memory.grade-lifecycle/v1', from: '2026-10-31T00:00:00Z', eligible: 5, final: 4, queued: 1, submitted: 1, judged: 2, unknown: 1, failed: 1, owner_reviewed: 0, oldest_backlog_age_seconds: 25200, reasons: { missing_final_handoff: 1, insufficient_evidence: 1 }, lineage: [{ provider: 'fixture', model: 'judge', model_revision: 'v1', rubric_sha256: null }] }])
  render(<GradeLifecycle days={days} />)
  expect(screen.getByRole('table').textContent).toContain('2026-10-31')
  expect(screen.getByText(/Historical audits do not fill this gap/)).toBeTruthy()
  expect(screen.getByText(/7 hours/)).toBeTruthy()
  expect(screen.getByText(/rubric: not retained/)).toBeTruthy()
  expect(gradeDays([{ eligible: -1 }])).toBeUndefined()
  expect(gradeDays(undefined)).toBeUndefined()
})

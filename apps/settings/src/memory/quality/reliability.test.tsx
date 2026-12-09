import { render, screen } from '@testing-library/react'
import { expect, it } from 'vitest'
import { LookupReliabilityPanel } from './LookupReliability'
import { lookupReliability } from './reliability-validation'
it('shows failures, fallback, missing classes and alarms without claiming missing data is healthy', () => {
  const value = lookupReliability({ window_start: '2026-10-16T00:00:00Z', window_end: '2026-10-16T12:00:00Z',
    requests: 22, completed: 20, failed: 2, degraded: 6, interrupted: 1, pending: 1, failure_rate: .1, degraded_rate: 1/3,
    providers: { 'memory.embedding': { calls: 20, completed: 20, failed: 3, failure_rate: .15, failure_classes: { timeout: { count: 2, rate: .1 }, unrecorded: { count: 1, rate: .05 } } } },
    alarms: { recall_failure_rate_high: true }, thresholds: { failure_rate: .05, degraded_rate: .1, minimum_calls: 20 } })!
  render(<LookupReliabilityPanel value={value} />)
  expect(screen.getByText(/2 failed/)).toBeTruthy()
  expect(screen.getByText(/Cause was not recorded/)).toBeTruthy()
  expect(screen.getByText(/unknown outcome/)).toBeTruthy()
  expect(screen.getByRole('status').textContent).toContain('needs attention')
  expect(lookupReliability({ ...value, failure_rate: 2 })).toBeNull()
  expect(lookupReliability(null)).toBeNull()
})

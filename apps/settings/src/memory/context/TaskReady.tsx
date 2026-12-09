import { MemoryError, supports } from '../client'
import { Ghost, NeedsUpdate } from '../../ui/parts'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
import { rate, type TaskReady } from './types'
export function TaskReadyEvidence({ client, caps }: Pick<PanelProps, 'client' | 'caps'>) {
  const supported = supports(caps, 'GET', '/scoreboard')
  const data = useResource('task-ready', async (signal) => {
    if (!supported) throw new MemoryError('coverage_incomplete')
    const value = (await client.request<{ task_ready?: TaskReady }>('/scoreboard', signal)).data.task_ready
    const v = value?.latest
    if (
      v &&
      (!Array.isArray(v.section_diagnostics) ||
        v.section_diagnostics.length > 7 ||
        !v.ineligible_reasons ||
        !Number.isFinite(v.eligible_count) ||
        !Number.isFinite(v.observation_count))
    )
      throw new MemoryError('upstream_invalid_response')
    return value ?? null
  })
  const latest = data.data?.latest
  if (!supported)
    return (
      <NeedsUpdate part="scoreboard">
        <section className="st-card ui-pad"><h3>Did the pack help?</h3><Ghost w="70%" /><Ghost w="45%" /></section>
      </NeedsUpdate>
    )
  return (
    <section aria-label="Task-ready evidence" className="st-card ui-pad">
      <h3>Task-ready evidence</h3>
      <button type="button" className="st-btn sm" disabled={data.loading || !supported} onClick={data.refresh}>
        Refresh task-ready evidence
      </button>
      {data.loading && <p role="status">Loading task-ready evidence…</p>}
      {data.error !== undefined && <Failure error={data.error} retry={data.refresh} />}
      {!latest ? (
        <p>
          No task-ready data available. An absent source adapter or missing telemetry is not a successful
          task.
        </p>
      ) : (
        <>
          <p>
            {latest.status === 'no_data' || latest.gate_status === 'no_data'
              ? 'No data'
              : latest.regressed
                ? 'Regressed'
                : latest.gate_status === 'baseline_collecting'
                  ? 'Baseline collecting'
                  : latest.gate_status === 'monitoring'
                    ? 'Monitoring'
                    : 'Unrecognized gate; verification required'}
          </p>
          <p>
            Evaluation {latest.task_ready_eval_id} · completed {latest.completed_at}. Stored evidence; not a
            live readiness check.
          </p>
          <p>
            {latest.eligible_count} eligible of {latest.observation_count} observations · minimum sample{' '}
            {latest.minimum_sample_size}
          </p>
          <p>
            Task-ready rate:{' '}
            {latest.status === 'no_data' || latest.gate_status === 'no_data'
              ? 'Unavailable; evaluation abstained'
              : rate(latest.task_ready_rate, latest.eligible_count)}
          </p>
          <p>
            Baseline {latest.baseline_eval_count} / {latest.baseline_days_required} days
          </p>
          {latest.no_data_reason && <p>{latest.no_data_reason.replaceAll('_', ' ')}</p>}
          <ul>
            {Object.entries(latest.ineligible_reasons).map(([reason, count]) => (
              <li key={reason}>
                {reason.replaceAll('_', ' ')}: {count}
              </li>
            ))}
          </ul>
          <ul>
            {latest.section_diagnostics.map((s) => (
              <li key={s.section}>
                {s.section.replaceAll('_', ' ')}: {s.yielded_execution_count} / {s.execution_count} executions
                · {rate(s.yield_rate, s.execution_count)}
              </li>
            ))}
          </ul>
        </>
      )}
    </section>
  )
}

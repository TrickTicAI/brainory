import { useState } from 'react'
import { guidance, label, stamp } from './model'
import { memoryHash, siteHref } from '../navigation'
import type { PanelProps } from '../registry'
import type { Reason } from './types'
import type { MemoryClient } from '../client'
import { Failure, useResource } from '../resource'
const numeric = new Set(
  'active_items pinned_items archived_items superseded_items entities graph_edges stale_items contradicted_items added_in_window samples failed failure_rate window_hours window_days baseline_window_days minimum_samples maximum_failure_rate minimum_sessions sessions hook_recalls deliberate_recalls remembers prior_deliberate_recalls sessions_per_day hook_recalls_per_day deliberate_recalls_per_day remembers_per_day episodic_handoff_items recent_items recent_uninjected_items episodic_handoff_share recent_uninjected_share episodic_handoff_threshold recent_uninjected_threshold with_items with_items_share minimum_with_items_share pending_unjudged pending_unsure pending_deferred pending_unavailable judged_24h judge_backlog_hours effective_threshold failed_jobs stranded_jobs pending pending_limit oldest_pending_age_days ttl_days degraded_after_days embedding_deferred distilled reembedded starvation_streak starvation_streak_threshold deferred_in_streak eligible_count observation_count minimum_sample_size task_ready_rate baseline_eval_count baseline_days_required execution_count yielded_execution_count yield_rate model_judgments bad_json_judgments bad_json total bad_json_share job_failure_window_hours'.split(
    ' ',
  ),
)
const times = new Set([
  'observed_at',
  'updated_at',
  'last_finished_at',
  'last_checked_at',
  'last_judged_at',
  'oldest_pending_at',
  'starvation_since',
  'completed_at',
])
const states = new Set([
  'healthy',
  'degraded',
  'disabled',
  'unreported',
  'no_data',
  'unknown',
  'queued',
  'running',
  'succeeded',
  'failed',
  'cancelled',
  'stalled',
  'rejected',
  'pending',
  'unsupported',
  'stale',
  'at_risk',
  'baseline_collecting',
  'monitoring',
  'completed',
  'unavailable',
  'paused',
  'off',
  'excluded',
])
const groups = new Set([
  'jobs',
  'job_failure_rates',
  'agents',
  'actors',
  'last_judge_run',
  'last_consolidate_run',
  'consolidation_embedding',
  'review_queue',
  'section_diagnostics',
  'latest',
])
/** Only explicitly non-content fields are visible without diagnostics consent. */
export function Metadata({ value }: { value: unknown }) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return <p>Not reported</p>
  return (
    <dl className="memory-health-metadata">
      {Object.entries(value).flatMap(([key, v]) => {
        if (numeric.has(key))
          return (
            <div key={key}>
              <dt>{label(key)}</dt>
              <dd>{typeof v === 'number' ? v : 'Unknown'}</dd>
            </div>
          )
        if (
          ['agent', 'actor_type', 'job_type', 'section'].includes(key) &&
          typeof v === 'string' &&
          /^[a-z][a-z0-9_.-]{0,79}$/.test(v)
        )
          return (
            <div key={key}>
              <dt>{label(key)}</dt>
              <dd>{label(v)}</dd>
            </div>
          )
        if (times.has(key))
          return (
            <div key={key}>
              <dt>{label(key)}</dt>
              <dd>{stamp(typeof v === 'string' ? v : null)}</dd>
            </div>
          )
        if (key === 'status' || key === 'gate_status')
          return (
            <div key={key}>
              <dt>{label(key)}</dt>
              <dd>{typeof v === 'string' && states.has(v) ? label(v) : 'Unknown state'}</dd>
            </div>
          )
        if (groups.has(key))
          return (
            <div key={key}>
              <dt>{label(key)}</dt>
              <dd>
                {Array.isArray(v) ? (
                  v.map((row, i) => (
                    <div key={i}>
                      <span>Group {i + 1}</span>
                      <Metadata value={row} />
                    </div>
                  ))
                ) : (
                  <Metadata value={v} />
                )}
              </dd>
            </div>
          )
        return []
      })}
    </dl>
  )
}
export function Diagnostics({
  value,
  consent,
  client,
}: {
  value: unknown
  consent: boolean
  client?: MemoryClient
}) {
  return consent ? (
    <DiagnosticsBody value={value} client={client} />
  ) : (
    <p>Raw diagnostics off. Non-content health telemetry remains available.</p>
  )
}
function DiagnosticsBody({ value, client }: { value: unknown; client?: MemoryClient }) {
  const [show, setShow] = useState(false)
  return (
    <div>
      <button onClick={() => setShow((v) => !v)}>
        {show ? 'Hide raw diagnostics' : 'Show raw diagnostics'}
      </button>
      {show &&
        (client ? (
          <DiagnosticRead client={client} />
        ) : (
          <pre className="memory-health-raw">{JSON.stringify(value, null, 2)}</pre>
        ))}
    </div>
  )
}
function DiagnosticRead({ client }: { client: MemoryClient }) {
  const raw = useResource('explicit-health-diagnostics', (signal) =>
    client.request('/health?include_diagnostics=true', signal),
  )
  return (
    <>
      {raw.loading && <p>Loading authorized diagnostics…</p>}
      {raw.error !== undefined && <Failure error={raw.error} retry={raw.refresh} />}
      {raw.data && <pre className="memory-health-raw">{JSON.stringify(raw.data.data, null, 2)}</pre>}
    </>
  )
}
export function WorkLinks({
  reason,
  client,
  navigate,
  openItem,
}: { reason: Reason & { item_id?: string } } & Pick<PanelProps, 'client' | 'navigate' | 'openItem'>) {
  return (
    <div className="memory-actions">
      {reason.candidate_id && (
        <a
          href={memoryHash({
            page: 'review',
            binding: client.binding,
            record: reason.candidate_id,
          })}
        >
          Open failed candidate
        </a>
      )}
      {reason.item_id && <button onClick={() => openItem(reason.item_id!)}>Open memory evidence</button>}
      {reason.setup_step && (
        <a href={siteHref('setup')}>Open model setup</a>
      )}
      <button
        onClick={() =>
          navigate(
            /policy|paused|excluded/.test(reason.code)
              ? 'privacy'
              : /review|candidate/.test(reason.code)
                ? 'review'
                : 'settings',
          )
        }
      >
        Review{' '}
        {/policy|paused|excluded/.test(reason.code)
          ? 'capture policy'
          : /review|candidate/.test(reason.code)
            ? 'candidates'
            : 'configuration'}
      </button>
    </div>
  )
}
export function Reasons({
  reasons,
  ...props
}: { reasons: Reason[] } & Pick<PanelProps, 'client' | 'navigate' | 'openItem'>) {
  return (
    <ul className="memory-health-reasons">
      {reasons.map((r, i) => (
        <li key={i}>
          <p>{guidance(r.code)}</p>
          <p>Observed {stamp(r.observed_at)}</p>
          <WorkLinks reason={r} {...props} />
        </li>
      ))}
    </ul>
  )
}
export function OutcomeHealth({ components }: { components?: Record<string, unknown> }) {
  return (
    <section aria-label="Outcome health">
      <h3>Outcome health</h3>
      {['corpus_composition', 'pretool_yield', 'agent_use', 'job_failure_rate'].map((key) => {
        const c = components?.[key] as Record<string, unknown> | undefined
        let sampled = false
        if (c && key === 'corpus_composition') sampled = Number(c.active_items) > 0
        if (c && key === 'pretool_yield') sampled = Number(c.samples) >= Number(c.minimum_samples)
        if (c && key === 'agent_use')
          sampled =
            Array.isArray(c.agents) &&
            c.agents.some((a) => a.sessions >= Number(c.minimum_sessions) || a.prior_deliberate_recalls > 0)
        if (c && key === 'job_failure_rate')
          sampled = Array.isArray(c.jobs) && c.jobs.some((j) => j.samples >= Number(c.minimum_samples))
        const state = !c
          ? 'Not reported'
          : c.status === 'disabled'
            ? 'Monitoring disabled'
            : c.status === 'degraded'
              ? 'Needs attention'
              : !sampled
                ? 'Insufficient data'
                : c.status === 'healthy'
                  ? 'No alarm for measured population'
                  : 'Unknown'
        return (
          <article key={key}>
            <h4>
              {label(key)} — {state}
            </h4>
            <Metadata value={c} />
          </article>
        )
      })}
    </section>
  )
}

import { useEffect, useState } from 'react'
import { CheckIcon, HealthIcon, QualityIcon, RefreshIcon, WarningIcon } from '../../icons'
import { PageHeader, Pill } from '../../kit'
import { publishBadges } from '../../ui/badges'
import { NeedsUpdate, Tabs, When } from '../../ui/parts'
import { FlowCard, reasonWords, type HomeHealth, type Stats } from '../overview/Overview'
import type { Destination } from '../navigation'
import { MemoryError, extension, supports } from '../client'
import type { PanelProps } from '../registry'
import { Coverage, modeName } from '../privacy/Privacy'
import { Failure, useResource } from '../resource'
import { MutationStatus, useMutation } from '../mutation'
import { Quality } from '../quality/Quality'
import { Diagnostics, Metadata, Reasons, WorkLinks } from './Evidence'
import { canConfigure, eligible, guidance, health, label, pulseState, stamp } from './model'
import type { Health as Snapshot } from './types'
import './health.css'
import { Ledger } from './Ledger'
import { JobActions } from './JobActions'
export function Health(props: PanelProps) {
  const quality = props.record === 'quality'
  return (
    <section className="memory-health ui-page">
      <PageHeader icon={quality ? <QualityIcon /> : <HealthIcon />} tone="work" title={quality ? 'Quality' : 'Health'}>
        {quality ? 'Is memory helping your agents? The target is 9 of 10.' : 'Whether memory is working, step by step, and what to do when it is not.'}
      </PageHeader>
      <Tabs label="Health views" value={quality ? 'quality' : 'activity'} onChange={(id) => props.selectRecord?.(id)}
        tabs={[{ id: 'activity', label: 'Activity' }, { id: 'quality', label: 'Quality' }]} />
      {quality ? <Quality {...props} /> : <Activity {...props} />}
    </section>
  )
}

/** Each part of the pipeline in plain words, from the service's own figures (crates/…/memory/health/mod.rs). */
function componentCard(name: string, v: Record<string, unknown>) {
  const n = (k: string) => (typeof v[k] === 'number' ? (v[k] as number) : undefined)
  const t = (k: string) => (typeof v[k] === 'string' ? (v[k] as string) : null)
  switch (name) {
    case 'worker': return { title: 'Background worker', words: v.status === 'healthy' ? 'Running' : 'Not running', at: t('last_seen_at'), atWord: 'last seen' }
    case 'traffic': return { title: 'Memory sent to agents', words: `${n('injections_in_window') ?? '—'} sent · ${n('activity_in_window') ?? '—'} session updates heard`, at: t('last_injection_at'), atWord: 'last sent' }
    case 'policy': return { title: 'Capture', words: `${modeName(t('mode') ?? undefined)}${v.paused ? ' · paused' : ''}`, at: null, atWord: '' }
    case 'review_queue': return { title: 'Review queue', words: `${n('pending') ?? 0} waiting${n('overdue') ? ` · ${n('overdue')} over ${n('slo_days') ?? 7} days` : ''}`, at: t('oldest_pending_at'), atWord: 'oldest' }
    case 'pipeline': return { title: 'Background jobs', words: `${n('running_jobs') ?? 0} running · ${n('queued_jobs') ?? 0} queued${n('failed_jobs_in_window') ? ` · ${n('failed_jobs_in_window')} failed` : ''} · ${n('learning_waiting') ?? 0} waiting to learn`, at: null, atWord: '' }
    case 'quality': return { title: 'Quality alarms', words: n('active_alarms') ? `${n('active_alarms')} active` : 'None active', at: null, atWord: '' }
    case 'providers': return { title: 'Paid search providers', words: v.status === 'healthy' ? 'Accepting calls' : 'Refusing calls', at: null, atWord: '' }
    default: return undefined
  }
}
const tone = (status: unknown) => (status === 'healthy' ? 'ok' : status === 'disabled' || status === 'unconfigured' ? 'off' : status === 'dead' || status === 'offline' ? 'bad' : 'warn')

function Activity(props: PanelProps) {
  const { client, caps } = props
  const [filter, setFilter] = useState('all')
  const [ledger, setLedger] = useState(false)
  const [snoozed, setSnoozed] = useState<string[]>([])
  const data = useResource('health', async (signal) => {
    if (!supports(caps, 'GET', '/health')) throw new MemoryError('coverage_incomplete')
    return health(client, signal)
  })
  const policy = useResource('health-policy', (signal) =>
    extension(caps, 'GET', '/controls/policy')
      ? client.policy(caps.scope.scope_type === 'global_user' ? 'account' : 'project', undefined, signal)
      : Promise.resolve(undefined),
  )
  const stats = useResource('health-stats', async (signal) => (supports(caps, 'GET', '/stats') ? (await client.request<Stats>('/stats', signal)).data : undefined))
  const h = data.data
  useEffect(() => {
    if (h) publishBadges({ health: h.reasons.length ? { count: h.reasons.length, tone: h.state === 'dead' ? 'bad' : 'warn' } : undefined })
  }, [h])
  const stateTone = !h ? 'off' : h.state === 'healthy' ? 'ok' : h.state === 'dead' ? 'bad' : 'warn'
  const go = (page: Destination, record?: string) => (record ? props.selectRecord?.(record) : props.navigate(page))
  return (
    <div className="ui-page">
      <div className="ui-row-head">
        <span className="ui-inline">
          <Pill tone={stateTone}>{h ? pulseState(h) : 'Checking…'}</Pill>
          {h?.checked_at && <span className="ui-muted ui-small">checked <When at={h.checked_at} /></span>}
          {h?.pending_refresh && <span className="ui-faint ui-small">· worker refresh pending</span>}
        </span>
        <span className="ui-inline">
          <button type="button" className="st-btn sm" disabled={data.loading || data.error !== undefined} onClick={() => { data.refresh(); policy.refresh(); stats.refresh() }}>
            <RefreshIcon size={13} />Refresh activity
          </button>
        </span>
      </div>
      {data.loading && !h && <p role="status" className="ui-muted">Checking pipeline evidence…</p>}
      {data.error !== undefined && <Failure error={data.error} retry={data.refresh} />}
      {h?.reasons.filter((r) => !snoozed.includes(r.code)).map((r) => {
        const w = reasonWords(r.code, h as unknown as HomeHealth)
        return (
          <div key={`${r.code}:${r.component}`} className={`ui-strip ${h.state === 'dead' ? 'bad' : 'warn'}`} role="alert">
            <WarningIcon size={18} />
            <span className="ui-strip-words"><b>{w.title}.</b> <span className="ui-muted">{w.words}</span>
              {r.observed_at && <span className="ui-faint"> · since <When at={r.observed_at} /></span>}</span>
            <span className="ui-strip-actions">
              {w.action === 'Open Health' ? (
                <button type="button" className="st-btn sm primary" onClick={() => { setFilter('failed'); document.getElementById('health-activity')?.scrollIntoView({ block: 'start' }) }}>Show what failed</button>
              ) : (
                <button type="button" className="st-btn sm primary" onClick={() => go(w.fix, w.action === 'Open Quality' ? 'quality' : undefined)}>{w.action}</button>
              )}
              <button type="button" className="st-btn sm ghost" onClick={() => setSnoozed((s) => [...s, r.code])}>Hide for now</button>
            </span>
          </div>
        )
      })}
      {h && !h.reasons.length && (
        <div className="ui-strip ok" role="status"><CheckIcon size={16} /><span className="ui-strip-words"><b>No alarm is on.</b> <span className="ui-muted">Every step reported in on time.</span></span></div>
      )}
      {h && <FlowCard health={h as unknown as HomeHealth} stats={stats.data} title="The pipeline" />}
      {h && (
        <div className="ui-grid ui-cols-3 ui-enter">
          {Object.entries(h.components).map(([name, value]) => {
            const card = componentCard(name, value)
            const gated = ['corpus_composition', 'pretool_yield', 'agent_use', 'job_failure_rate', 'live_quality'].includes(name) && !eligible(h.population)
            return (
              <section key={name} className="st-card ui-pad ui-component" aria-label={label(name)}>
                <div className="ui-row-head"><h3>{card?.title ?? label(name)}</h3><Pill tone={tone(value.status)}>{label(String(value.status ?? 'unknown'))}</Pill></div>
                {card ? (
                  <p className="ui-small">{card.words}{card.at && <span className="ui-faint"> · {card.atWord} <When at={card.at} /></span>}</p>
                ) : value.status === 'disabled' || value.status === 'unconfigured' ? (
                  <p className="ui-muted ui-small">Not switched on. That is not a failure.</p>
                ) : gated ? (
                  <p className="ui-muted ui-small">Withheld until the service proves it counts only real user work. Alarms still show.</p>
                ) : (
                  <details className="ui-more"><summary>Figures</summary><Metadata value={value} /></details>
                )}
              </section>
            )
          })}
        </div>
      )}
      <section className="st-card ui-pad">
        <div className="ui-row-head">
          <h3>Capture and coverage</h3>
          <button type="button" className="st-btn sm ghost" onClick={() => props.navigate('privacy')}>Inspect capture policy and coverage</button>
        </div>
        <Coverage caps={caps} />
        {policy.error !== undefined && <Failure error={policy.error} retry={policy.refresh} />}
        {policy.data && (
          <p className="ui-small">
            Effective policy: {modeName(policy.data.effective.mode)}{policy.data.effective.paused ? ' · paused' : ''} · {policy.data.application}.{' '}
            {policy.data.inherited ? `Inherited from ${policy.data.inherited.from}. ` : ''}
            {policy.data.exclusions?.length ?? 'Unknown'} never-capture rules. Paused, Off and excluded work is not quietly replayed later.
          </p>
        )}
      </section>
      <section className="st-card ui-pad">
        <div className="ui-row-head">
          <h3>Delivery history</h3>
          {(supports(caps, 'GET', '/injections') || supports(caps, 'GET', '/write-decisions')) && (
            <button type="button" className="st-btn sm" onClick={() => setLedger((v) => !v)}>{ledger ? 'Close delivery history' : 'Open delivery history'}</button>
          )}
        </div>
        {supports(caps, 'GET', '/injections') || supports(caps, 'GET', '/write-decisions')
          ? ledger && <Ledger {...props} />
          : <NeedsUpdate part="deliveries" />}
      </section>
      {h?.activity && (
        <section className="st-card ui-pad" id="health-activity">
          <div className="ui-row-head">
            <h3>Work activity</h3>
            <label className="ui-filter">
              <span>Activity filter</span>
              <select value={filter} onChange={(e) => setFilter(e.target.value)}>
                <option value="all">All reported work</option>
                <option value="failed">Failed / stalled / rejected</option>
                <option value="policy">Paused / Off / excluded</option>
                <option value="non_user">Probe / internal / setup / replay</option>
              </select>
            </label>
          </div>
          {h.activity.length === 0 ? (
            <p className="ui-muted">No work in this window. Quiet is not proof that all is well.</p>
          ) : (
            <div className="ui-list ui-activity">
              {h.activity
                .filter(
                  (a) =>
                    filter === 'all' ||
                    (filter === 'failed' && ['failed', 'stalled', 'rejected'].includes(a.state)) ||
                    (filter === 'policy' && /paused|off_scope|excluded|policy/.test(a.reason_code ?? '')) ||
                    (filter === 'non_user' && a.purpose !== 'user'),
                )
                .map((a) => (
                  <article key={a.id} data-health-work={a.id} className="ui-item">
                    <Pill tone={['failed', 'stalled', 'rejected'].includes(a.state) ? 'bad' : a.state === 'succeeded' ? 'ok' : 'off'}>{label(a.state)}</Pill>
                    <span className="ui-item-main">
                      <span className="ui-item-title">{label(a.stage)}</span>
                      <span className="ui-item-sub">{a.purpose === 'user' ? 'User work' : 'Excluded from user quality'} · <When at={a.at} />{a.reason_code ? ` · ${guidance(a.reason_code)}` : ''}</span>
                    </span>
                    <WorkLinks reason={{ ...a, code: a.reason_code ?? '', component: a.stage }} {...props} />
                    <JobActions work={a} refresh={data.refresh} {...props} />
                  </article>
                ))}
            </div>
          )}
        </section>
      )}
      {h && (
        <details className="st-card ui-pad ui-more">
          <summary>Alarm settings</summary>
          <Configuration key={String(h.revision)} snapshot={h} {...props} refresh={data.refresh} />
        </details>
      )}
      {h && (
        <details className="st-card ui-pad ui-more">
          <summary>Technical details</summary>
          <Reasons reasons={h.reasons} {...props} />
          <Diagnostics client={client} consent={policy.data?.diagnostic_content_consent === true && policy.error === undefined && !policy.loading} value={h} />
          <p className="ui-faint ui-small">Last worker check {stamp(h.checked_at)} · response checked {stamp(data.checked ? new Date(data.checked).toISOString() : null)}.</p>
        </details>
      )}
    </div>
  )
}
export function Configuration({
  snapshot: h,
  refresh,
  ...props
}: { snapshot: Snapshot; refresh: () => void } & PanelProps) {
  const [enabled, setEnabled] = useState(h.configuration?.enabled ?? false)
  const [hours, setHours] = useState(String(h.configuration?.stale_after_hours ?? 24))
  const mutation = useMutation(props.client, refresh)
  const writable = canConfigure(props.caps, h)
  const valid = Number.isInteger(Number(hours)) && Number(hours) >= 1 && Number(hours) <= 720
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault()
        if (!writable || !valid || !props.caps.fence) return
        void mutation.run({
          method: 'PUT',
          path: '/health/config',
          body: { enabled, stale_after_hours: Number(hours) },
          revision: h.revision,
          fence: props.caps.fence,
          key: crypto.randomUUID(),
        })
      }}
    >
      <p className="ui-muted ui-small">
        Controls monitoring only. Saving configuration is not proof of memory quality; the next worker
        snapshot must be checked.
      </p>
      {!writable && <NeedsUpdate part="scoreboard" />}
      {!writable && <p className="ui-small">Today: monitoring {h.configuration?.enabled === false ? 'off' : 'on'} · stale after {h.configuration?.stale_after_hours ?? 24} hours{h.alarm ? ` · banner snoozes for ${h.alarm.banner_snooze_hours} h · reminds again after ${h.alarm.renotify_after_hours} h` : ''}.</p>}
      <label className="ui-check">
        <input
          type="checkbox"
          checked={enabled}
          disabled={!writable || mutation.pending}
          onChange={(e) => setEnabled(e.target.checked)}
        />
        Enable pulse monitoring
      </label>
      <label className="ui-filter">
        Stale after (hours)
        <input
          type="number"
          min={1}
          max={720}
          step={1}
          value={hours}
          disabled={!writable || mutation.pending}
          onChange={(e) => setHours(e.target.value)}
        />
      </label>
      <div className="ui-inline">
      <button
        className="st-btn sm primary"
        disabled={
          !writable || !valid || mutation.pending || Boolean(mutation.error) || Boolean(mutation.reply)
        }
      >
        Save alarm settings
      </button>
      <button type="button" className="st-btn sm ghost" onClick={refresh}>
        Reload alarm settings
      </button>
      </div>
      <MutationStatus mutation={mutation} client={props.client} />
    </form>
  )
}

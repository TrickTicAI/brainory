import { useEffect, useState, type ReactNode } from 'react'
import { useOptionalApp } from '../../app-context'
import type { Overview as ModelOverview } from '../../api/types'
import { ArrowIcon, CheckIcon, ClockIcon, HomeIcon, PlusIcon, RecallIcon, ReviewIcon, WarningIcon } from '../../icons'
import { Card, Dialog, PageHeader } from '../../kit'
import { pageHref } from '../../router'
import { publishBadges } from '../../ui/badges'
import { Meter, Ring } from '../../ui/charts'
import { KINDS, LiveDot, When, kindOf, useToast } from '../../ui/parts'
import { takeIntent } from '../../ui/intent'
import { roleName } from '../../words'
import { supports, type MemoryClient } from '../client'
import { offersDailySummary } from '../quality/Scorecard'
import { memoryHash, type Destination } from '../navigation'
import { Failure, useResource } from '../resource'
import { MutationStatus, useMutation } from '../mutation'
import { modeName } from '../privacy/Privacy'
import { initialFilters, type Binding, type Capabilities, type Item, type ScorecardReport, type ScorecardSection } from '../types'
import type { Candidate } from '../review/types'

/** `GET /stats` and `GET /health` as the service answers them (crates/…/memory/health/mod.rs). */
export interface Stats {
  active_items?: number
  archived_items?: number
  pinned_items?: number
  pending_candidates?: number
  active_by_kind?: Record<string, number>
}
interface HealthComponents {
  worker?: { status: string; last_seen_at?: string | null }
  traffic?: { status: string; injections_in_window?: number; activity_in_window?: number; last_injection_at?: string | null; last_activity_at?: string | null }
  policy?: { status: string; mode?: string; paused?: boolean }
  review_queue?: { status: string; pending?: number; overdue?: number; oldest_pending_at?: string | null; slo_days?: number }
  pipeline?: { status: string; queued_jobs?: number; running_jobs?: number; failed_jobs_in_window?: number; failure_window_hours?: number; learning_waiting?: number }
  quality?: { status: string; active_alarms?: number }
  providers?: { status: string; refusing?: Refusal[]; note?: string }
}
/** A paid search provider that refuses calls, in the service's own words (crates/…/memory/health/refusals.rs). */
export interface Refusal { provider: string; since: string; what: string; why: string; then: string }
export interface HomeHealth {
  state: string
  checked_at: string | null
  reasons: { code: string; component: string; observed_at?: string | null; message?: string }[]
  components: HealthComponents
  silence?: { window_hours: number; injections_in_window: number; activity_in_window: number }
}

/** Which provider, for which step, since when, what it means and what to do. */
function refusalWords(refusing: Refusal[], note = '') {
  const names = [...new Set(refusing.map((r) => r.provider))]
  return {
    title: names.length ? `${names.join(' and ')} ${names.length > 1 ? 'refuse' : 'refuses'} search calls` : 'A paid provider refuses search calls',
    words: [...refusing.map((r) => `${r.what}. This began ${new Date(r.since).toLocaleString()}: ${r.why}. ${r.then}`), note].join(' ').trim(),
  }
}

/** What each health reason means and where it is fixed, in plain words. */
export function reasonWords(code: string, health?: HomeHealth): { title: string; words: string; fix: Destination; action: string } {
  const c = health?.components
  switch (code) {
    case 'memory_worker_offline':
      return { title: 'Background work has stopped', words: 'No memory worker reported in the last minute, so learning and checks are paused.', fix: 'health', action: 'Open Health' }
    case 'memory_traffic_dead':
      return { title: 'Agents are working but get no memory', words: `${c?.traffic?.activity_in_window ?? 'Some'} session updates arrived in the last ${health?.silence?.window_hours ?? 6} hours, but nothing was recalled.`, fix: 'clients', action: 'Check agents' }
    case 'memory_traffic_stale':
      return { title: 'No memory was recalled lately', words: `Nothing was recalled in the last ${health?.silence?.window_hours ?? 6} hours.`, fix: 'clients', action: 'Check agents' }
    case 'memory_review_queue_needs_attention':
      return { title: `${c?.review_queue?.overdue ?? 'Some'} memories waited too long for review`, words: `Over ${c?.review_queue?.slo_days ?? 7} days in the queue.`, fix: 'review', action: 'Review now' }
    case 'memory_jobs_failed':
      return { title: `${c?.pipeline?.failed_jobs_in_window ?? 'Some'} background jobs failed`, words: `In the last ${c?.pipeline?.failure_window_hours ?? 6} hours. Nothing is lost; they can run again.`, fix: 'health', action: 'Open Health' }
    case 'memory_provider_refused':
      return { ...refusalWords(c?.providers?.refusing ?? [], c?.providers?.note), fix: 'setup', action: 'Open Models' }
    case 'memory_quality_alarm':
      return { title: 'A quality alarm is on', words: 'Memory quality dropped below its guard.', fix: 'health', action: 'Open Quality' }
    default:
      return { title: code.replaceAll('_', ' '), words: 'The service reported this.', fix: 'health', action: 'Open Health' }
  }
}

export function Overview({
  client,
  caps,
  invalidate,
  models = true,
  binding,
}: {
  client: MemoryClient
  caps: Capabilities
  navigate: (page: Destination) => void
  invalidate: () => void
  models?: boolean
  binding?: Binding
}) {
  const [remember, setRemember] = useState<string | undefined>(() => takeIntent('remember'))
  const data = useResource('home', async (signal) => {
    const [stats, health, recent, candidates] = await Promise.all([
      supports(caps, 'GET', '/stats') ? client.request<Stats>('/stats', signal).then((r) => r.data).catch(() => undefined) : undefined,
      supports(caps, 'GET', '/health') ? client.request<HomeHealth>('/health?include_diagnostics=false', signal).then((r) => r.data).catch(() => undefined) : undefined,
      supports(caps, 'GET', '/items') ? client.list({ ...initialFilters }, undefined, 0, signal).then((p) => p.items.slice(0, 6)).catch(() => [] as Item[]) : ([] as Item[]),
      supports(caps, 'GET', '/candidates')
        ? client.request<{ items?: Candidate[] }>('/candidates?status=pending&limit=4', signal).then((r) => r.data.items ?? []).catch(() => [] as Candidate[])
        : ([] as Candidate[]),
    ])
    return { stats, health, recent, candidates }
  })
  const pending = data.data?.stats?.pending_candidates ?? data.data?.health?.components.review_queue?.pending
  const reasons = data.data?.health?.reasons ?? []
  useEffect(() => {
    if (!data.data) return
    publishBadges({
      review: pending,
      health: reasons.length ? { count: reasons.length, tone: data.data.health?.state === 'dead' ? 'bad' : 'warn' } : undefined,
    })
  }, [data.data, pending, reasons.length])
  const href = (page: Destination, record?: string) =>
    page === 'setup' || page === 'settings' ? pageHref('models') : memoryHash({ page, binding: client.binding, record })
  const health = data.data?.health
  const traffic = health?.components.traffic
  const mode = modeName(caps.fence?.mode)
  const project = binding?.scope.scope_type === 'project' ? binding.scope.upstream_project_id : 'your own memory'

  return (
    <div className="ui-page">
      <PageHeader icon={<HomeIcon />} tone="work" title="Home"
        actions={<>
          <button type="button" className="st-btn" disabled={!supports(caps, 'POST', '/candidates')} onClick={() => setRemember('')}><PlusIcon size={14} />Remember a fact</button>
          <a className="st-btn primary" href={href('recall')}><RecallIcon size={14} />Ask memory</a>
        </>}>
        <span className="ui-inline"><LiveDot tone={caps.fence?.paused || caps.fence?.mode !== 'learn' ? 'warn' : 'ok'} />
          {caps.fence?.paused ? 'Learning is paused' : mode === 'Learn' ? 'Learning' : mode} in {project}
          {health?.checked_at && <> · checked <When at={health.checked_at} /></>}</span>
      </PageHeader>
      {data.error !== undefined && <Failure error={data.error} retry={data.refresh} />}
      <div className="ui-grid ui-wide-left ui-enter">
        <ScoreCard client={client} caps={caps} binding={binding} />
        <NeedsYou pending={pending} overdue={health?.components.review_queue?.overdue} health={health} href={href} loading={data.loading} models={models} />
      </div>
      <div className="ui-grid ui-cols-4 ui-enter">
        <KindsTile stats={data.data?.stats} />
        <section className="st-card ui-stat">
          <div className="ui-stat-label">Waiting for review</div>
          <div className="ui-stat-value">{pending ?? '—'}</div>
          <div className={`ui-stat-delta ${health?.components.review_queue?.overdue ? 'down' : ''}`}>
            {health?.components.review_queue?.oldest_pending_at ? <>oldest <When at={health.components.review_queue.oldest_pending_at} /></> : 'nothing old'}
          </div>
          <a className="st-btn sm ui-stat-action" href={href('review')}>Open Review</a>
        </section>
        <section className="st-card ui-stat">
          <div className="ui-stat-label">Sent to agents</div>
          <div className="ui-stat-value">{traffic?.injections_in_window ?? '—'}</div>
          <div className="ui-stat-delta">in the last {health?.silence?.window_hours ?? 6} hours{traffic?.last_injection_at && <> · last <When at={traffic.last_injection_at} /></>}</div>
        </section>
        <section className="st-card ui-stat">
          <div className="ui-stat-label">Heard from agents</div>
          <div className="ui-stat-value">{traffic?.activity_in_window ?? '—'}</div>
          <div className="ui-stat-delta">session updates in {health?.silence?.window_hours ?? 6} hours{traffic?.last_activity_at && <> · last <When at={traffic.last_activity_at} /></>}</div>
        </section>
      </div>
      <div className="ui-grid ui-wide-left ui-enter">
        <FlowCard health={health} stats={data.data?.stats} />
        <RecentCard items={data.data?.recent ?? []} candidates={data.data?.candidates ?? []} href={(id) => memoryHash({ page: 'library', binding: client.binding, item: id })} reviewHref={href('review')} />
      </div>
      {models && <ModelsCard />}
      {remember !== undefined && <Remember client={client} caps={caps} invalidate={invalidate} initial={remember} onClose={() => setRemember(undefined)} />}
    </div>
  )
}

/** This project's score from the account report: the ring, its three parts and how they moved. */
function ScoreCard({ client, caps, binding }: { client: MemoryClient; caps: Capabilities; binding?: Binding }) {
  const offered = offersDailySummary(caps)
  const report = useResource(`home-score:${offered}`, async (signal) => (offered ? client.scorecard(false, signal) : undefined))
  const section = pickSection(report.data, binding)
  const parts: [string, string, keyof ScorecardSection['scores'], number][] = [
    ['Used', 'Memory reaches the agents', 'used', 1],
    ['Helping', 'Agents found it useful', 'helping', 7],
    ['Looked after', 'Checked and cleaned up', 'looked_after', 3],
  ]
  return (
    <section className="st-card ui-score">
      {!offered ? (
        <div className="ui-pad"><h3>Memory score</h3><p className="ui-muted">This memory service version does not report a score yet.</p></div>
      ) : report.error !== undefined ? (
        <div className="ui-pad"><Failure error={report.error} retry={report.refresh} /></div>
      ) : !report.data ? (
        <div className="ui-pad ui-muted" role="status">Checking the memory score…</div>
      ) : !section ? (
        <div className="ui-pad"><h3>Memory score</h3><p className="ui-muted">No score for this project yet. It appears after its first full day of use.</p></div>
      ) : (
        <div className="ui-score-body">
          <Ring value={section.scores.overall.value} max={report.data.scale} target={report.data.target} />
          <div className="ui-score-side">
            <div className="ui-kicker">Memory score{report.data.day ? ` · ${report.data.day}` : ''}</div>
            <div className="ui-score-parts">
              {parts.map(([label, hint, key, s]) => {
                const m = section.scores[key]
                const week = section.trends['7'][key].value
                return (
                  <div key={key} title={m.reason ?? hint}>
                    <span className="ui-muted">{label}</span>
                    <b className="ui-num">{m.value == null ? '—' : m.value.toFixed(1)}</b>
                    <Meter value={(m.value ?? 0) / report.data!.scale} color={`var(--series-${s})`} label={`${label}: ${m.value ?? 'not available'}`} />
                    {week != null && <small className={week >= 0 ? 'ui-up' : 'ui-down'}>{week >= 0 ? '+' : ''}{week.toFixed(1)} this week</small>}
                  </div>
                )
              })}
            </div>
            <div className="ui-score-trend" aria-label="Change in the overall score">
              {scoreTrend(section)}
            </div>
            {section.reasons[0] && <p className="ui-muted ui-score-reason">{section.reasons[0]}</p>}
          </div>
        </div>
      )}
    </section>
  )
}
export function pickSection(report: ScorecardReport | undefined, binding?: Binding): ScorecardSection | undefined {
  if (!report) return undefined
  const row = binding && report.projects.find((p) => p.binding_id === binding.scope.binding_id)
  const chosen = row && !('unavailable' in row) ? row : report.summary
  return 'unavailable' in chosen ? undefined : chosen
}
function scoreTrend(section: ScorecardSection): ReactNode {
  return (['1', '7', '30'] as const).map((days) => {
    const v = section.trends[days].overall.value
    return (
      <span key={days} className="ui-trend-chip">
        <span className="ui-faint">{days === '1' ? 'Since yesterday' : `${days} days`}</span>
        <b className={v == null ? '' : v >= 0 ? 'ui-up' : 'ui-down'}>{v == null ? '—' : `${v >= 0 ? '▲' : '▼'} ${Math.abs(v).toFixed(1)}`}</b>
      </span>
    )
  })
}

function NeedsYou({ pending, overdue, health, href, loading, models }: {
  pending?: number
  overdue?: number
  health?: HomeHealth
  href: (page: Destination, record?: string) => string
  loading: boolean
  models: boolean
}) {
  const app = useOptionalApp()
  const roles = useResource(`home-roles:${models && Boolean(app)}`, async () => (models && app ? app.api.overview().catch(() => undefined) : undefined))
  const items: { icon: ReactNode; tone: 'warn' | 'bad' | 'info'; title: string; words: string; href: string; action: string; primary?: boolean }[] = []
  if (pending) items.push({ icon: <ReviewIcon />, tone: overdue ? 'warn' : 'info', title: `${pending} ${pending === 1 ? 'memory is' : 'memories are'} waiting for review`,
    words: overdue ? `${overdue} waited more than a week.` : 'New facts are kept only after review.', href: href('review'), action: 'Review now', primary: true })
  for (const reason of health?.reasons ?? []) {
    if (reason.code === 'memory_review_queue_needs_attention' && pending) continue
    const r = reasonWords(reason.code, health)
    items.push({ icon: <WarningIcon />, tone: health?.state === 'dead' ? 'bad' : 'warn', title: r.title, words: r.words, href: href(r.fix, r.action === 'Open Quality' ? 'quality' : undefined), action: r.action })
  }
  for (const role of roles.data?.roles ?? [])
    if (role.state === 'failing') items.push({ icon: <WarningIcon />, tone: 'bad', title: `${roleName(role.role)} is failing`, words: role.reason ?? 'Its last call failed.', href: pageHref('models', role.role), action: `Fix ${roleName(role.role)}` })
  for (const account of roles.data?.accounts ?? [])
    if (account.state === 'sign_in_again') items.push({ icon: <ClockIcon />, tone: 'warn', title: `${account.name} needs you to sign in again`, words: 'Its models stay chosen and start again after sign-in.', href: pageHref('accounts', account.provider), action: 'Sign in again' })
  return (
    <section className="st-card ui-pad">
      <h3>Needs you</h3>
      {loading && !items.length ? <p className="ui-muted" role="status">Checking…</p>
        : !items.length ? (
          <div className="ui-calm"><span className="ui-calm-icon"><CheckIcon size={20} /></span><div><b>Nothing needs you</b><p className="ui-muted">Review is clear and nothing is wrong. Memory carries on by itself.</p></div></div>
        ) : (
          <div className="ui-needs">
            {items.slice(0, 4).map((item) => (
              <div key={item.title} className={`ui-need ${item.tone}`}>
                <span className="ui-need-icon" aria-hidden="true">{item.icon}</span>
                <div className="ui-item-main"><div className="ui-item-title">{item.title}</div><div className="ui-muted ui-small">{item.words}</div></div>
                <a className={`st-btn sm${item.primary ? ' primary' : ''}`} href={item.href}>{item.action}</a>
              </div>
            ))}
          </div>
        )}
    </section>
  )
}

function KindsTile({ stats }: { stats?: Stats }) {
  const kinds = Object.entries(stats?.active_by_kind ?? {}).sort((a, b) => b[1] - a[1])
  const total = stats?.active_items ?? kinds.reduce((s, [, n]) => s + n, 0)
  return (
    <section className="st-card ui-stat">
      <div className="ui-stat-label">Memories</div>
      <div className="ui-stat-value">{stats ? total.toLocaleString('en-US') : '—'}</div>
      <div className="ui-stat-delta">{stats?.pinned_items ? `${stats.pinned_items} pinned` : 'kept and in use'}</div>
      {kinds.length > 0 && (
        <>
          <div className="ui-kindbar" role="img" aria-label={kinds.map(([k, n]) => `${kindOf(k).plural} ${n}`).join(', ')}>
            {kinds.map(([k, n]) => <i key={k} className="ui-grow" style={{ width: `${(n / Math.max(1, total)) * 100}%`, background: `var(--series-${kindOf(k).series})` }} />)}
          </div>
          <div className="ui-kindbar-legend">{kinds.slice(0, 3).map(([k, n]) => <span key={k}><i style={{ background: `var(--series-${kindOf(k).series})` }} />{kindOf(k).plural} {n}</span>)}</div>
        </>
      )}
    </section>
  )
}

/** The last hours of work as a flow: heard → waiting to learn → jobs → review → kept → recalled. */
export function FlowCard({ health, stats, title = 'The last few hours' }: { health?: HomeHealth; stats?: Stats; title?: string }) {
  const c = health?.components
  const hours = health?.silence?.window_hours ?? 6
  const steps = [
    { name: 'Heard', value: c?.traffic?.activity_in_window, hint: 'session updates', warn: c?.traffic?.status === 'dead' },
    { name: 'To learn', value: c?.pipeline?.learning_waiting, hint: 'waiting', warn: false },
    { name: 'Jobs', value: c ? (c.pipeline?.running_jobs ?? 0) + (c.pipeline?.queued_jobs ?? 0) : undefined, hint: c?.pipeline?.failed_jobs_in_window ? `${c.pipeline.failed_jobs_in_window} failed` : 'running or queued', warn: Boolean(c?.pipeline?.failed_jobs_in_window) },
    { name: 'Review', value: c?.review_queue?.pending, hint: c?.review_queue?.overdue ? `${c.review_queue.overdue} overdue` : 'waiting', warn: Boolean(c?.review_queue?.overdue) },
    { name: 'Kept', value: stats?.active_items, hint: 'memories', warn: false },
    { name: 'Recalled', value: c?.traffic?.injections_in_window, hint: `in ${hours} h`, warn: c?.traffic?.status === 'stale' || c?.traffic?.status === 'dead' },
  ]
  const worker = c?.worker?.status === 'healthy'
  return (
    <section className="st-card ui-pad">
      <h3>{title}</h3>
      <p className="ui-muted ui-small">What happened to what your agents said, step by step{worker ? '. The lines move while the background worker runs.' : '.'}</p>
      <ol className={`ui-flowline${worker ? ' live' : ''}`} aria-label="Memory pipeline">
        {steps.map((s, i) => (
          <li key={s.name} className={`ui-flowstep${s.warn ? ' warn' : ''}`} style={{ animationDelay: `${i * 70}ms` }}>
            <span className="ui-flowstep-name">{s.name}<i aria-hidden="true" /></span>
            <b className="ui-num">{s.value == null ? '—' : s.value.toLocaleString('en-US')}</b>
            <small>{s.hint}</small>
          </li>
        ))}
      </ol>
      {c?.worker && !worker && <div className="ui-strip warn"><ClockIcon size={16} /><span className="ui-strip-words"><b>Background work is not running.</b> <span className="ui-muted">What agents say is kept safe and processed when it starts again.</span></span></div>}
    </section>
  )
}

function RecentCard({ items, candidates, href, reviewHref }: { items: Item[]; candidates: Candidate[]; href: (id: string) => string; reviewHref: string }) {
  const rows = [
    ...candidates.map((c) => ({ id: c.id, at: c.created_at, kind: c.kind, title: c.title, words: 'waiting for review', link: reviewHref })),
    ...items.map((i) => ({ id: i.id, at: i.created_at, kind: i.kind, title: i.title, words: `${kindOf(i.kind).label} kept`, link: href(i.id) })),
  ].sort((a, b) => Date.parse(b.at) - Date.parse(a.at)).slice(0, 6)
  return (
    <section className="st-card ui-pad">
      <h3 className="ui-inline">Latest <LiveDot /></h3>
      {rows.length === 0 ? <p className="ui-muted">Nothing new yet. New memories show here as agents save them.</p> : (
        <div className="ui-feed">
          {rows.map((r) => (
            <a key={r.id} className="ui-item" href={r.link}>
              <KindIconSafe kind={r.kind} />
              <span className="ui-item-main"><span className="ui-item-title">{r.title}</span><span className="ui-item-sub">{r.words} · <When at={r.at} /></span></span>
            </a>
          ))}
        </div>
      )}
    </section>
  )
}
const KindIconSafe = ({ kind }: { kind: string }) => {
  const k = KINDS[kind] ? kind : 'note'
  const info = kindOf(k)
  return <span className="ui-kind" style={{ width: 26, height: 26, color: `var(--series-${info.series})` }} aria-hidden="true">
    <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round"><path d={info.glyph} /></svg>
  </span>
}

/** The account's models in one row: each role's state, and a link to fix any that fail. */
function ModelsCard() {
  const app = useOptionalApp()
  const data = useResource(`home-models:${Boolean(app)}`, async () => (app ? app.api.overview().catch(() => undefined) : undefined))
  const o: ModelOverview | undefined = data.data ?? undefined
  if (!o) return null
  if (!o.setup.working && !o.setup.models_chosen)
    return (
      <Card title="Turn on search by meaning" lead="Memory still saves and finds notes by their words. Connect a model account and pick models to turn on the rest."
        actions={<a className="st-btn primary sm" href={pageHref('models')}>Get started<ArrowIcon size={14} /></a>}>
        <span hidden />
      </Card>
    )
  return (
    <section className="st-card ui-pad">
      <div className="ui-row-head"><h3>Models</h3><a className="st-link" href={pageHref('models')}>Open Models</a></div>
      <div className="ui-grid ui-cols-4 ui-models">
        {o.roles.map((r) => (
          <a key={r.role} className="ui-model" href={pageHref('models', r.role)}>
            <span className={`ui-model-dot ${r.state}`} aria-hidden="true" />
            <span className="ui-item-main"><b>{roleName(r.role)}</b><span className="ui-item-sub">{r.model?.name ?? (r.state === 'off' ? 'Off' : 'Mixed')}</span></span>
            <span className="ui-faint ui-small">{r.today.calls.toLocaleString('en-US')} today</span>
          </a>
        ))}
      </div>
    </section>
  )
}

function Remember({
  client,
  caps,
  invalidate,
  initial,
  onClose,
}: {
  client: MemoryClient
  caps: Capabilities
  invalidate: () => void
  initial: string
  onClose: () => void
}) {
  const [title, setTitle] = useState(initial)
  const [text, setText] = useState('')
  const [source, setSource] = useState('')
  const [applicability, setApplicability] = useState('workspace')
  const [reviewed, setReviewed] = useState(false)
  const mutation = useMutation(client, invalidate)
  const toast = useToast()
  useEffect(() => {
    if (mutation.reply) toast({ text: <>Sent “{title}” to review</> })
  }, [mutation.reply]) // eslint-disable-line react-hooks/exhaustive-deps
  const general = caps.scope.scope_type === 'global_user' ? 'owner_preference' : 'project'
  return (
    <Dialog title="Remember a fact" onClose={onClose} testId="remember" actions={<>
      <button type="button" className="st-btn ghost" onClick={onClose}>{mutation.reply ? 'Close' : 'Cancel'}</button>
      <button form="remember-form" className="st-btn primary" disabled={applicability === 'workspace' || !reviewed || mutation.pending || Boolean(mutation.error) || Boolean(mutation.reply)}>
        Submit for review
      </button>
    </>}>
      <form
        id="remember-form"
        className="st-form"
        onSubmit={(e) => {
          e.preventDefault()
          if (!caps.fence || applicability === 'workspace' || !reviewed) return
          void mutation.run({
            method: 'POST',
            path: '/candidates',
            key: crypto.randomUUID(),
            fence: caps.fence,
            body: {
              scope: { type: caps.scope.scope_type, id: caps.scope.upstream_project_id },
              title,
              content: text,
              kind: 'note',
              confidence: 'uncertain',
              sensitivity: 'normal',
              sources: [{ type: 'manual', id: crypto.randomUUID(), evidence_note: source, metadata: {} }],
              ...(applicability === 'project' ? {} : { applicability: { kind: applicability } }),
              metadata: { owner_review_required: true },
            },
          })
        }}
      >
        <p className="ui-muted">It goes to Review first. Nothing is kept until you approve it there.</p>
        <div className="st-field-wide"><label htmlFor="remember-title">Title</label>
          <input id="remember-title" required maxLength={200} value={title} onChange={(e) => setTitle(e.target.value)} /></div>
        <div className="st-field-wide"><label htmlFor="remember-fact">Fact</label>
          <textarea id="remember-fact" required maxLength={50000} value={text} onChange={(e) => setText(e.target.value)} /></div>
        <div className="st-field-wide"><label htmlFor="remember-source">Where it comes from</label>
          <textarea id="remember-source" required value={source} onChange={(e) => setSource(e.target.value)} /></div>
        <div className="st-field-wide"><label htmlFor="remember-scope">Applies to</label>
          <select id="remember-scope" value={applicability} onChange={(e) => { setApplicability(e.target.value); setReviewed(false) }}>
            <option value="workspace">This workspace — verification required</option>
            <option value={general}>{caps.scope.scope_type === 'global_user' ? 'General personal preference' : 'Project-wide fact for review'}</option>
          </select></div>
        {applicability === 'workspace' ? (
          <p className="ui-muted ui-small">A verified workspace is not available here yet. Choose the project-wide option; it will not silently become a fact for every project.</p>
        ) : (
          <label className="ui-check"><input type="checkbox" checked={reviewed} onChange={(e) => setReviewed(e.target.checked)} /> I mean this as a general fact for this {caps.scope.scope_type === 'global_user' ? 'account' : 'project'}, subject to review.</label>
        )}
        <MutationStatus mutation={mutation} client={client} />
      </form>
    </Dialog>
  )
}


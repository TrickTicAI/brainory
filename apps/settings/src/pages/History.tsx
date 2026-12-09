import { useState } from 'react'
import { ROLES, type HistoryEntry, type Role } from '../api/types'
import { useAction, useApp, useLoad } from '../app-context'
import { relativeTime, shortDate } from '../format'
import { AccountsIcon, HistoryIcon, ModelsIcon } from '../icons'
import { Card, EmptyState, LoadError, Loading, Notice, PageHeader, Segmented } from '../kit'
import { pageHref } from '../router'
import { errorWords, roleName } from '../words'

/** What changed, as one sentence. */
export function historySentence(entry: HistoryEntry): string {
  const account = entry.account ?? 'an account'
  const role = (ROLES as readonly string[]).includes(entry.subject) ? roleName(entry.subject as Role) : 'A role'
  switch (`${entry.kind}/${entry.action}`) {
    case 'account/cli_version_qualified': return `${account} now uses qualified CLI version ${entry.cliVersion ?? ''}`
    case 'account/cli_check_rate_limited': return entry.rateLimitedUntil
      ? `${cliName(entry.subject, account)} release checks were rate limited until ${clock(entry.rateLimitedUntil)} UTC on ${shortDate(entry.rateLimitedUntil)}`
      : `${cliName(entry.subject, account)} release checks were rate limited`
    case 'account/cli_policy_changed': return entry.cliPolicy?.mode === 'stay'
      ? `Set ${account} to stay on CLI version ${entry.cliPolicy.version}`
      : `Set ${account} to follow the latest qualified CLI version`
    case 'account/connected': return `Connected ${account}`
    case 'account/replaced': return `Replaced the saved key for ${account}`
    case 'account/signed_in': return `Signed in to ${account}`
    case 'account/removed': return `Removed ${account}`
    case 'account/admitted': return `Model rules now allow checking a key with ${account}`
    case 'model/applied': return entry.model ? `${role} now uses ${entry.model}` : `${role} was turned off`
    case 'model/admitted': return `Model rules now allow ${entry.account ?? 'a new address'} for ${role}`
    case 'index/started': return `Started re-indexing every memory${entry.model ? ` for ${entry.model}` : ''}`
    case 'index/cancelled': return 'Stopped the re-index'
    case 'limits/raised': return 'Raised call limits for every existing policy in the account'
    case 'worker/opened': return 'Turned background work on'
    case 'worker/closed': return 'Turned background work off'
    default: return 'Changed a setting'
  }
}

/** The CLI by name: its account may not be connected yet. */
const cliName = (provider: string, account: string) =>
  provider === 'codex-subscription' ? 'Codex' : provider === 'claude-subscription' ? 'Claude Code' : account

const actorName = (actor: string) => actor === 'owner' ? 'Owner' : actor === 'agent' ? 'An agent' : actor === 'system' ? 'Memory' : actor

type Filter = 'all' | 'account' | 'model' | 'owner' | 'agent'
const FILTERS: { value: Filter; label: string }[] = [
  { value: 'all', label: 'All' }, { value: 'account', label: 'Accounts' }, { value: 'model', label: 'Models' },
  { value: 'owner', label: 'By you' }, { value: 'agent', label: 'By agents' },
]
const shows = (filter: Filter, entry: HistoryEntry) => filter === 'all' || (filter === 'owner' || filter === 'agent' ? entry.actor === filter
  : filter === 'model' ? entry.kind !== 'account' : entry.kind === 'account')
const dayKey = (at: string) => at.slice(0, 10)
const clock = (at: string) => new Date(at).toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit', timeZone: 'UTC' })
const dayTitle = (at: string, now: number) => {
  const days = Math.floor((Date.UTC(new Date(now).getUTCFullYear(), new Date(now).getUTCMonth(), new Date(now).getUTCDate()) - Date.parse(`${dayKey(at)}T00:00:00Z`)) / 86_400_000)
  return days === 0 ? 'Today' : days === 1 ? 'Yesterday' : new Date(at).toLocaleDateString('en-GB', { weekday: 'long', day: 'numeric', month: 'short', year: 'numeric', timeZone: 'UTC' })
}

/** Who changed which account or model, and when. Newest first, grouped by day (UTC). */
export function HistoryPage() {
  const { api, now } = useApp()
  const { state, busy, reload, set } = useLoad(app => app.api.history())
  const more = useAction()
  const [filter, setFilter] = useState<Filter>('all')
  const [loadingOlder, setLoadingOlder] = useState(false)
  const older = () => more.run('older', async () => {
    if (state.status !== 'ready' || state.data.older === undefined) return
    setLoadingOlder(true)
    try {
      const next = await api.history(state.data.older)
      set({ entries: [...state.data.entries, ...next.entries], older: next.older })
    } finally { setLoadingOlder(false) }
  })
  const entries = state.status === 'ready' ? state.data.entries.filter(entry => shows(filter, entry)) : []
  const days: { key: string; entries: HistoryEntry[] }[] = []
  for (const entry of entries) {
    const key = dayKey(entry.at)
    if (days.at(-1)?.key === key) days.at(-1)!.entries.push(entry)
    else days.push({ key, entries: [entry] })
  }
  return <div className="st-page">
    <PageHeader icon={<HistoryIcon />} tone="app" title="History"
      actions={state.status === 'ready' && state.data.entries.length > 0 && <Segmented small label="Show" value={filter} onChange={setFilter} options={FILTERS} />}>
      Every change to accounts and models: who made it, and when.
    </PageHeader>
    {state.status === 'loading' && <Loading>Loading the history…</Loading>}
    {state.status === 'error' && <LoadError error={state.error} onRetry={reload} busy={busy} />}
    {state.status === 'ready' && <Card testId="history"
      footer={state.data.older !== undefined ? <>
        <span className="grow">{more.error && errorWords(more.error.error)}</span>
        <button type="button" className="st-btn" disabled={loadingOlder} onClick={older}>{loadingOlder ? 'Loading…' : 'Show older changes'}</button>
      </> : undefined}>
      {state.data.entries.length === 0
        ? <EmptyState icon={<HistoryIcon size={20} />} title="No changes yet"
            action={<a className="st-btn" href={pageHref('accounts')}>Open Accounts</a>}>
            Connecting an account or applying a model adds a line here.
          </EmptyState>
        : entries.length === 0 ? <p className="st-hint">No change of this kind in what is loaded.</p>
          : days.map(day => <section key={day.key} className="st-tl-day" aria-label={dayTitle(day.entries[0].at, now())}>
            <h4>{dayTitle(day.entries[0].at, now())}</h4>
            <ol className="st-tl">
              {day.entries.map(entry => <li key={entry.id} className={`st-row st-tl-item k-${entry.kind}`}>
                <span className="st-tl-dot" aria-hidden="true">{entry.kind === 'account' ? <AccountsIcon size={13} /> : <ModelsIcon size={13} />}</span>
                <span className="st-tl-words"><b>{historySentence(entry)}</b>
                  <span>{actorName(entry.actor)} · <time dateTime={entry.at} title={new Date(entry.at).toUTCString()}>{relativeTime(entry.at, now())}</time></span></span>
                <span className="st-hint">{clock(entry.at)} UTC</span>
              </li>)}
            </ol>
          </section>)}
    </Card>}
    {more.error && state.status === 'ready' && state.data.older === undefined && <Notice tone="bad" role="alert">{errorWords(more.error.error)}</Notice>}
  </div>
}

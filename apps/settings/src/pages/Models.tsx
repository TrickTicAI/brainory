import { useEffect, useState } from 'react'
import type { Account, Reindex, Role, RoleConfig, RoleResult, RoleStatus, Worker } from '../api/types'
import { useAction, useApp, useLoad, usePoll } from '../app-context'
import { accountInitials, count, lastDays, money, price, relativeTime } from '../format'
import { AccountsIcon, HistoryIcon, ModelsIcon } from '../icons'
import { Sparkline } from '../ui/charts'
import { DeviceLoginDialog } from './DeviceLogin'
import { Card, ConfirmDialog, EmptyState, LoadError, Loading, Notice, PageHeader, Pill, Row } from '../kit'
import { pageHref } from '../router'
import { ROLE_WORDS, errorWords } from '../words'
import { FallbackSettings } from './FallbackSettings'
import { BackgroundWork, Checklist, ModelsStatus, ReindexProblems, ReindexProgress, SignedOut } from './Overview'

/** How long the page keeps asking, after it opens or after an apply, while projects pick a change up. */
const FOLLOW_MS = 3 * 60_000

/** `guide`: shown inside the first-run guide, which has its own steps and status, so only the role cards. */
export function ModelsPage({ anchor, guide = false }: { anchor?: string; guide?: boolean }) {
  const { now } = useApp()
  const roles = useLoad(app => app.api.roles())
  const reindex = useLoad(app => app.api.reindex())
  const overview = useLoad(app => app.api.overview())
  const week = useLoad(app => app.api.usage(7), '7')
  const [followUntil, setFollowUntil] = useState(() => now() + FOLLOW_MS)
  // Kept here, not in the card that opens it: the card goes away the moment the sign-in is approved, and the pop-up should still say so.
  const [signingIn, setSigningIn] = useState<Account>()
  usePoll(reindex.state.status === 'ready' && reindex.state.data.state === 'running', reindex.reload)
  // Projects take up to a minute to pick up an applied choice; show the count as it rises.
  const behind = roles.state.status === 'ready' && roles.state.data.some(config => config.applied && config.status.projects.following < config.status.projects.total)
  usePoll(behind && now() < followUntil, roles.reload)
  const ready = roles.state.status === 'ready'
  useEffect(() => {
    if (ready && anchor) document.getElementById(`role-${anchor}`)?.scrollIntoView?.({ block: 'start' })
  }, [ready, anchor])

  const replace = (next: RoleConfig) => {
    if (roles.state.status === 'ready') roles.set(roles.state.data.map(role => role.role === next.role ? next : role))
  }
  const refresh = () => { roles.reload(); overview.reload() }
  const loaded = overview.state.status === 'ready' ? overview.state.data : undefined
  const summary = guide ? undefined : loaded
  const days = lastDays(7, now())
  const rows = week.state.status === 'ready' ? week.state.data.rows : undefined
  const weekly = (role: Role) => rows && days.map(date => rows.filter(row => row.role === role && row.date === date).reduce((sum, row) => sum + row.calls, 0))

  return <div className="st-page st-page-wide">
    <PageHeader icon={<ModelsIcon />} tone="work" title="Models"
      actions={!guide && <a className="st-btn sm" href={pageHref('history')}><HistoryIcon size={14} />Changes</a>}>
      One model for each memory job, used by every project. Test a choice, then apply it to every project at once.
    </PageHeader>
    {summary?.accounts.filter(account => account.state === 'sign_in_again')
      .map(account => <SignedOut key={account.provider} account={account} onSignIn={() => setSigningIn(account)} />)}
    {summary && !(summary.setup.working || summary.setup.models_chosen) && <Checklist setup={summary.setup} />}
    {summary && (summary.setup.working || summary.setup.models_chosen) && <ModelsStatus overview={summary} />}
    {roles.state.status === 'loading' && <Loading>Loading the models…</Loading>}
    {roles.state.status === 'error' && <LoadError error={roles.state.error} onRetry={roles.reload} busy={roles.busy} />}
    {roles.state.status === 'ready' && <div className="st-role-grid">
      {roles.state.data.map(config => <RoleCard key={config.role} config={config} onChange={next => { replace(next); overview.reload() }}
        status={loaded?.roles.find(role => role.role === config.role)} week={weekly(config.role)} start={anchor === config.role}
        reindex={config.role === 'search' && reindex.state.status === 'ready' ? reindex.state.data : undefined}
        onApplied={() => { setFollowUntil(now() + FOLLOW_MS); overview.reload(); if (config.role === 'search') reindex.reload() }}
        onReindex={next => reindex.set(next)} />)}
    </div>}
    {summary && <Work worker={summary.worker} reindex={reindex.state.status === 'ready' ? reindex.state.data : summary.reindex}
      search={roles.state.status === 'ready' ? roles.state.data.find(config => config.role === 'search')?.applied?.name : undefined} onChanged={refresh} />}
    {signingIn && <DeviceLoginDialog account={signingIn} onConnected={refresh} onClose={() => setSigningIn(undefined)} />}
  </div>
}

/** Background work and the search index, under the four roles. */
function Work({ worker, reindex, search, onChanged }: { worker: Worker; reindex: Reindex; search?: string; onChanged: () => void }) {
  return <>{worker.models !== 'on' && <BackgroundWork worker={worker} onChanged={onChanged} />}<Card testId="work">
    {worker.models === 'on' && <Row label="Background work" description="Writer and Judge run on their own when agents save. Off means memories wait in Review.">
      <Pill tone="ok">On for every project</Pill>
    </Row>}
    <Row label="Search index" description={reindex.state === 'running' ? `Re-indexing every memory${reindex.model ? ` for ${reindex.model.name}` : ''}.`
      : reindex.state === 'failed' ? 'The last re-index did not finish. Some projects keep their old index.'
        : reindex.state === 'cancelled' ? 'The last re-index was stopped. Projects that had not switched keep their old index.'
          : search ? `Every memory is indexed with ${search}.` : 'No Search model yet, so memories are found by their words.'}
      after={<>{reindex.state === 'running' && <ReindexProgress reindex={reindex} />}<ReindexProblems reindex={reindex} /></>}>
      {reindex.state === 'running' ? <Pill tone="info">Running</Pill> : reindex.state === 'failed' || reindex.state === 'cancelled'
        ? <a className="st-btn sm" href={pageHref('models', 'search')}>Open Search</a> : search ? <Pill tone="ok">Ready</Pill> : <Pill tone="off">Off</Pill>}
    </Row>
  </Card></>
}

function RoleCard({ config, onChange, reindex, onApplied, onReindex, status: health, week, start }: {
  config: RoleConfig; onChange: (next: RoleConfig) => void; reindex?: Reindex; onApplied: () => void; onReindex: (next: Reindex) => void
  status?: RoleStatus; week?: number[]; start?: boolean
}) {
  const { api, now } = useApp()
  const action = useAction()
  const role: Role = config.role
  const words = ROLE_WORDS[role]
  // An account picked before its model is only on this page; the service hears about a complete choice.
  const [pendingAccount, setPendingAccount] = useState<string>()
  const [confirm, setConfirm] = useState<'apply' | 'cancel-reindex'>()
  // The service's sentence about the last test or apply.
  const [said, setSaid] = useState<{ what: 'test' | 'apply'; message: string }>()

  const accounts = config.choices.filter(choice => choice.connected)
  const accountKey = (choice: RoleConfig['choices'][number]) => choice.provider ?? ''
  const draft = config.draft?.choice === 'off' ? undefined : config.draft
  const selected = draft?.choice ?? config.applied?.choice
  const selectedAccount = accounts.find(choice => choice.models.some(model => model.choice === selected))
  const account = pendingAccount !== undefined ? accounts.find(choice => accountKey(choice) === pendingAccount) : selectedAccount
  const modelChoice = pendingAccount !== undefined ? '' : selected ?? ''
  const model = account?.models.find(candidate => candidate.choice === modelChoice)
  const changesModel = !!draft && draft.choice !== config.applied?.choice
  const canApply = changesModel && draft.state === 'passed'
  const running = reindex?.state === 'running'
  // The choose-test-apply flow opens from Change; it is open by itself while there is something to finish.
  const [editing, setEditing] = useState(() => !!start || !config.applied || (!!draft && draft.choice !== config.applied?.choice) || running)
  // A link to this role (#/models/search) opens its flow.
  useEffect(() => { if (start) setEditing(true) }, [start])
  const accountId = `account-${role}`
  const modelSelectId = `model-${role}`

  const settle = (what: 'test' | 'apply' | undefined, result: RoleResult) => {
    onChange(result.config)
    setSaid(what && { what, message: result.message })
    if (result.reindex) onReindex(result.reindex)
  }
  const chooseModel = (choice: string) => action.run('draft', async () => {
    settle(undefined, await api.draftRole(role, choice))
    setPendingAccount(undefined)
  })
  const runTest = () => action.run('test', async () => settle('test', await api.testRole(role)))
  const apply = () => action.run('apply', async () => {
    try { settle('apply', await api.applyRole(role)) } finally { setConfirm(undefined) }
    onApplied()
  })
  const changeReindex = (change: 'cancel' | 'start') => action.run(change, async () => {
    try { onReindex(await api.changeReindex(change)) } finally { setConfirm(undefined) }
    setSaid(undefined)
  })

  const pill = health?.state === 'working' ? <Pill tone="ok">Working</Pill> : health?.state === 'failing' ? <Pill tone="bad">Failing</Pill>
    : config.applied ? <Pill tone="ok">In use</Pill> : config.status.mixed ? <Pill tone="warn">Mixed</Pill> : <Pill tone="off">Off</Pill>
  const strict = role === 'search' || role === 'ranking'

  if (!accounts.length) {
    const offering = config.choices.map(choice => choice.name)
    const anyOf = new Intl.ListFormat('en', { type: 'disjunction' }).format(offering)
    return <Card id={`role-${role}`} testId={`role-${role}`} title={<>{words.name}{pill}</>} lead={words.does}>
      <EmptyState icon={<AccountsIcon size={20} />} title={offering.length ? 'Connect an account first' : `No ${words.name} models here`}
        action={offering.length ? <a className="st-btn primary" href={pageHref('accounts')}>Open Accounts</a> : undefined}>
        {offering.length ? `${words.name} models come from ${anyOf}. Connect ${offering.length === 1 ? 'it' : 'one'}, then choose a model here.`
          : `This memory service offers no ${words.name} models. ${words.whenOff}`}
      </EmptyState>
    </Card>
  }

  const status = !selected && pendingAccount === undefined ? 'Pick an account and a model.'
    : pendingAccount !== undefined ? 'Pick a model.'
      : !draft ? 'This is the model in use. Test checks that it still answers.'
        : draft.state === 'untested' ? "Not tested yet. Test makes a real call for each of this role's jobs."
          : draft.state === 'failed' ? 'The test failed, so Apply stays off.'
            : draft.state === 'expired' ? 'The test passed more than fifteen minutes ago. Test again before applying.'
              : `Test passed${draft.tested_at ? ` ${relativeTime(draft.tested_at, now())}` : ''}. ${changesModel ? 'Apply turns it on for every project.' : 'This model is already in use.'}`
  const inUseAccount = config.choices.find(choice => choice.provider === config.applied?.provider)?.name ?? config.status.account?.name
  const { following, total } = config.status.projects
  const refused = account?.models.filter(candidate => !candidate.allowed) ?? []
  const blocked = refused.length
  const reasons = [...new Set(refused.map(candidate => candidate.refused ?? 'The model rules do not allow it.'))]

  const fix = health?.fix === 'account' && health.account
    ? { href: pageHref('accounts', health.account.provider), label: `Fix ${health.account.name} in Accounts` }
    : undefined
  const calls = week?.reduce((sum, value) => sum + value, 0)
  const provider = config.applied?.provider ?? config.status.account?.provider ?? ''

  return <div className={editing ? 'st-role-cell wide' : 'st-role-cell'}><Card id={`role-${role}`} testId={`role-${role}`}
    title={<>{words.name}{pill}{changesModel && <Pill tone="info">Not applied yet</Pill>}</>}
    lead={<>{words.does}{editing && strict && ' Only models this release was tuned for are listed.'}</>}
    footer={editing && <>
      <span className="grow" id={`status-${role}`} data-testid={`status-${role}`}>{status}</span>
      {changesModel && <button type="button" className="st-btn ghost" disabled={!!action.busy}
        onClick={() => chooseModel(config.applied?.choice ?? 'off')}>Discard</button>}
      <button type="button" className="st-btn" disabled={!selected || pendingAccount !== undefined || !!action.busy} onClick={runTest}>
        {action.busy === 'test' ? 'Testing…' : 'Test'}
      </button>
      <button type="button" className="st-btn primary" disabled={!canApply || !!action.busy} aria-describedby={`status-${role}`}
        onClick={() => role === 'search' && config.applied ? setConfirm('apply') : void apply()}>
        {action.busy === 'apply' ? 'Applying…' : 'Apply to every project'}
      </button>
    </>}>
    <div className="st-role-model">
      <span className={`st-account-badge p-${provider}`} aria-hidden="true">{inUseAccount ? accountInitials(inUseAccount) : '–'}</span>
      <div className="st-role-model-words">
        <b>{config.applied?.name ?? (config.status.mixed ? 'Different models for its jobs' : 'No model yet')}</b>
        <span>{inUseAccount ? `through ${inUseAccount}` : words.whenOff}</span>
      </div>
      <button type="button" className="st-btn sm" aria-expanded={editing} aria-controls={`edit-${role}`} onClick={() => setEditing(value => !value)}>
        {editing ? 'Close' : 'Change'}</button>
    </div>
    {week && <Sparkline values={week} color={`var(--series-${ROLE_SERIES[role]})`} label={`${words.name} calls on each of the last 7 days`} />}
    <p className="st-role-glance">
      {calls !== undefined && <span><b>{count(calls)}</b> calls this week</span>}
      {health && <span><b>{money(health.today.cost_usd)}</b> today</span>}
      {health?.last_success_at && <span>last ok {relativeTime(health.last_success_at, now())}</span>}
      {config.applied && <span data-testid={`projects-${role}`}>{following === total
        ? `All ${count(total)} projects use it.` : `${count(following)} of ${count(total)} projects use it so far; the rest follow within a minute.`}</span>}
    </p>
    {health?.state === 'failing' && <Notice tone="bad" role="alert" action={fix ? <a className="st-btn sm" href={fix.href}>{fix.label}</a>
      : !editing && <button type="button" className="st-btn sm" onClick={() => setEditing(true)}>Change the model</button>}>
      {health.reason ?? 'The last call failed.'}
    </Notice>}
    {editing && <div id={`edit-${role}`} className="st-role-edit">
    <Row label="Account" htmlFor={accountId} description={!account ? 'The account whose key pays for the calls.'
      : account.flat_rate ? 'A subscription: calls are included, not billed per use.' : 'Calls are billed by this account per use.'}>
      <select id={accountId} value={account ? accountKey(account) : '?'} disabled={!!action.busy}
        onChange={event => {
          const next = event.target.value
          setSaid(undefined)
          setPendingAccount(selectedAccount && next === accountKey(selectedAccount) ? undefined : next)
        }}>
        {!account && <option value="?">Choose an account</option>}
        {accounts.map(choice => <option key={accountKey(choice)} value={accountKey(choice)}>{choice.name}</option>)}
      </select>
    </Row>
    <Row label="Model" htmlFor={modelSelectId}
      description={!model ? 'Choose from what this account offers right now.'
        // No price is kept for a model whose provider lists none: the provider bills it, and limits spending on the key.
        : model.price || !account?.provider || account.flat_rate ? `Costs ${price(model.price, account?.flat_rate ?? false)}.`
          : `Billed by ${account.name} at its own prices. A spending limit is set on the key, at ${account.name}.`}>
      <select id={modelSelectId} value={modelChoice} disabled={!account || !!action.busy}
        onChange={event => { if (event.target.value) void chooseModel(event.target.value) }}>
        {!model && <option value="">Choose a model</option>}
        {account?.models.map(candidate => <option key={candidate.choice} value={candidate.choice} disabled={!candidate.allowed}>
          {candidate.name}{!candidate.allowed && ' (not allowed here)'}
        </option>)}
      </select>
    </Row>
    {blocked > 0 && account && <Notice tone="info" role="status">
      {blocked === account.models.length ? `${account.name}'s models for ${words.name}` : `${count(blocked)} of ${account.name}'s models`} cannot
      be tested or applied here. {reasons.join(' ')}
    </Notice>}
    <Row label="In use now" testId={`in-use-${role}`} description={config.applied
      ? <><b>{config.applied.name}</b>{inUseAccount && ` through ${inUseAccount}`}.</>
      : config.status.mixed ? "This role's jobs use different models, set outside this page. Applying a choice here gives them one."
        : <>Nothing yet. {words.whenOff}</>} />

    {config.status.state === 'failing' && !health && <Notice tone="bad" role="alert">{config.status.reason ?? 'The last call failed.'}</Notice>}
    {role === 'search' && changesModel && !running && <Notice tone="warn" role="status">
      {config.applied
        ? 'Changing the Search model re-indexes every memory. Search keeps using the old index until the new one is ready, and nothing is lost.'
        : 'Applying a Search model indexes every memory once. Search by meaning starts in each project when its index is ready.'}
    </Notice>}
    {reindex && running && <Row label={`Re-indexing every memory${reindex.model ? ` for ${reindex.model.name}` : ''}`}
      description="You can keep using memory while this runs. Its progress is under Search index, below.">
      <button type="button" className="st-btn" disabled={!!action.busy} onClick={() => setConfirm('cancel-reindex')}>Stop</button>
    </Row>}
    {reindex && (reindex.state === 'cancelled' || reindex.state === 'failed') && <Row
      label={reindex.state === 'failed' ? 'The re-index did not finish' : 'The re-index was stopped'}
      description={`${count(reindex.projects.ready)} of ${count(reindex.projects.total)} projects use the new index. The others keep their old one, and nothing was removed.`}>
      <button type="button" className="st-btn" disabled={!!action.busy} onClick={() => changeReindex('start')}>
        {action.busy === 'start' ? 'Starting…' : reindex.state === 'failed' ? 'Try again' : 'Continue'}
      </button>
    </Row>}
    {said?.what === 'test' && draft?.state === 'failed' && !action.error && <Notice tone="bad" role="alert">{said.message} Nothing in use was changed.</Notice>}
    {!said && draft?.state === 'failed' && draft.reason && !action.error && <Notice tone="bad" role="alert">{draft.reason} Nothing in use was changed.</Notice>}
    {action.error && <Notice tone="bad" role="alert">{errorWords(action.error.error)}</Notice>}
    {said?.what === 'apply' && !action.error && <Notice tone="ok" role="status">{said.message}</Notice>}
    </div>}

    {(role === 'writer' || role === 'judge') && <FallbackSettings config={config} />}
    {confirm === 'apply' && draft && <ConfirmDialog title="Re-index every memory?" confirmLabel="Apply and re-index" busy={action.busy === 'apply'}
      onCancel={() => setConfirm(undefined)} onConfirm={apply}>
      <p>Switching Search to <strong>{draft.model?.name ?? 'this model'}</strong> indexes every memory again. It can take a while and uses the new model for each memory.</p>
      <p>Search keeps using the old index until the new one is ready. You can stop it at any time and nothing is lost.</p>
    </ConfirmDialog>}
    {confirm === 'cancel-reindex' && <ConfirmDialog title="Stop the re-index?" confirmLabel="Stop the re-index" danger busy={action.busy === 'cancel'}
      onCancel={() => setConfirm(undefined)} onConfirm={() => changeReindex('cancel')}>
      <p>Projects that already switched keep the new index. The others keep their old one. Nothing is removed, and you can continue it later from where it stopped.</p>
    </ConfirmDialog>}
  </Card></div>
}

const ROLE_SERIES: Record<Role, number> = { search: 1, ranking: 7, writer: 2, judge: 4 }

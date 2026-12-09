import { useEffect, useState, type FormEvent } from 'react'
import { ApiError } from '../api/client'
import type { Account, AccountResult } from '../api/types'
import { useAction, useApp, useLoad } from '../app-context'
import { accountInitials, shortDate } from '../format'
import { AccountsIcon } from '../icons'
import { Card, ConfirmDialog, EmptyState, LoadError, Loading, Notice, PageHeader, Pill } from '../kit'
import { pageHref } from '../router'
import { errorWords, listRoles, providerWords, secretNoun } from '../words'
import { DeviceLoginDialog } from './DeviceLogin'
import { CliVersion } from './CliVersion'

export function AccountsPage({ anchor }: { anchor?: string }) {
  const { state, busy, reload } = useLoad(app => app.api.accounts())
  const ready = state.status === 'ready'
  // A link from Overview names the account to fix; bring its card into view once.
  useEffect(() => {
    if (ready && anchor) document.getElementById(`account-${anchor}`)?.scrollIntoView?.({ block: 'start' })
  }, [ready, anchor])

  const linked = state.status === 'ready' ? state.data.filter(account => account.state !== 'not_connected') : []
  const others = state.status === 'ready' ? state.data.filter(account => account.state === 'not_connected') : []
  return <div className="st-page st-page-wide">
    <PageHeader icon={<AccountsIcon />} tone="agents" title="Accounts">
      Where memory's models come from. Keys are kept encrypted and never shown again.
    </PageHeader>
    {state.status === 'loading' && <Loading>Loading your accounts…</Loading>}
    {state.status === 'error' && <LoadError error={state.error} onRetry={reload} busy={busy} />}
    {state.status === 'ready' && state.data.length === 0 && <Card><EmptyState icon={<AccountsIcon size={20} />} title="This install offers no accounts">
      No model in this memory service needs an account. Ask your agent to check how it was installed.
    </EmptyState></Card>}
    {/* One grid, so a card keeps what it said when its account moves between the groups. */}
    {state.status === 'ready' && state.data.length > 0 && <div className="st-account-grid">{[
      ...(linked.length ? [<p className="st-eyebrow" key="linked">Connected</p>] : []),
      ...linked.map(account => <AccountCard key={account.provider} account={account} onChanged={reload} />),
      ...(others.length ? [<p className="st-eyebrow" key="others">{linked.length ? 'Add another' : 'Connect an account'}</p>] : []),
      ...others.map(account => <AccountCard key={account.provider} account={account} onChanged={reload} />),
    ]}</div>}
  </div>
}

const how = (account: Account) => account.kind === 'device_login' ? 'Sign in with ChatGPT' : account.kind === 'setup_token' ? 'Sign in with Claude' : 'API key'

function AccountCard({ account, onChanged }: { account: Account; onChanged: () => void }) {
  const { api } = useApp()
  const action = useAction()
  const [secret, setSecret] = useState('')
  const [replacing, setReplacing] = useState(false)
  const [confirmRemove, setConfirmRemove] = useState(false)
  const [signingIn, setSigningIn] = useState(false)
  const [connecting, setConnecting] = useState(false)
  // What the service said about the last connect, test or remove.
  const [result, setResult] = useState<AccountResult>()
  const words = providerWords(account.provider, account.name)
  const noun = secretNoun(account.kind)
  const connected = account.state !== 'not_connected'
  const inputId = `secret-${account.provider}`

  const run = (what: string, send: () => Promise<AccountResult>, after?: (answer: AccountResult) => void) => action.run(what, async () => {
    setResult(undefined)
    const answer = await send()
    setResult(answer)
    after?.(answer)
    onChanged()
  })
  const save = (event: FormEvent) => {
    event.preventDefault()
    void run('save', async () => {
      if (!secret.trim()) throw new ApiError('secret_missing', 422)
      return api.saveKey(account.provider, secret.trim())
    }, answer => {
      // A refused key stays in the box to be corrected; a saved one is gone from the page.
      if (answer.changed) { setSecret(''); setReplacing(false); setConnecting(false) }
    })
  }
  const test = () => run('test', () => api.testAccount(account.provider))
  const remove = () => run('remove', async () => {
    try { return await api.removeAccount(account.provider) } finally { setConfirmRemove(false) }
  })

  const pill = account.state === 'connected' ? <Pill tone="ok">Connected</Pill>
    : account.state === 'sign_in_again' ? <Pill tone="bad">Sign in again</Pill>
      : account.state === 'unchecked' ? <Pill tone="warn">Not checked yet</Pill> : <Pill tone="off">Not connected</Pill>
  const lost = account.state === 'sign_in_again'
  const signIn = () => { setResult(undefined); action.clear(); setSigningIn(true) }

  const secretForm = <form className="st-secret" onSubmit={save}>
    {/* The field only ever holds what is being typed now; a saved key never comes back from the service. */}
    <input id={inputId} type="password" autoComplete="off" spellCheck={false} placeholder={`Paste the ${noun}`} value={secret}
      aria-label={`${account.name} ${noun}`} onChange={event => setSecret(event.target.value)} />
    <button type="submit" className="st-btn primary" disabled={action.busy === 'save'}>
      {action.busy === 'save' ? 'Saving…' : connected ? 'Test and save' : 'Connect'}
    </button>
    {(replacing || connecting) && <button type="button" className="st-btn ghost" onClick={() => { setReplacing(false); setConnecting(false); setSecret(''); action.clear() }}>Cancel</button>}
  </form>

  const saved = `Saved${account.saved_at ? ` on ${shortDate(account.saved_at)}` : ''}. It is never shown again.`
  const signs = account.kind !== 'api_key'
  const feedback = <>
    {account.background_pause && <div role="status" className="st-hint">
      Background memory work is paused: this account reached its usage or rate limit.
      {' '}{account.background_pause.reset_known ? 'Limited until' : 'Next recovery check'} {new Date(account.background_pause.until).toLocaleString()}.
      {' '}{account.background_pause.waiting} tasks are waiting. Work resumes automatically when the account is available.
    </div>}
    {(account.provider === 'codex-subscription' || account.provider === 'claude-subscription') && <CliVersion provider={account.provider} />}
    {action.error && <Notice tone="bad" role="alert">{errorWords(action.error.error)}</Notice>}
    {result && !action.error && (result.tested === 'failed'
      ? <Notice tone="bad" role="alert">{result.message}{result.next && ` ${result.next}`}</Notice>
      : <Notice tone={result.tested === 'passed' ? 'ok' : 'info'} role="status">{result.message}{result.next && ` ${result.next}`}</Notice>)}
  </>
  const badge = <span className={`st-account-badge p-${account.provider}`} aria-hidden="true">{accountInitials(account.name)}</span>

  const view = !connected ? <article className="st-card st-account-tile" id={`account-${account.provider}`} data-testid={`account-${account.provider}`}>
    {badge}
    <h3>{account.name}<span className="sr-only">{pill}</span></h3>
    <p className="st-account-how">{how(account)}</p>
    <p className="st-account-lead">{words.lead}</p>
    {connecting && !signs && <div className="st-account-connect">
      <p className="st-hint">{words.where}</p>
      {secretForm}
    </div>}
    {!connecting && <button type="button" className="st-btn sm" onClick={() => signs ? signIn() : (setConnecting(true), setResult(undefined), action.clear())}>
      {signs ? 'Sign in' : 'Connect'}</button>}
    {feedback}
  </article>

    : <article className="st-card st-account-card" id={`account-${account.provider}`} data-testid={`account-${account.provider}`}>
    <header className="st-account-head">
      {badge}
      <div><h3>{account.name}{pill}</h3>
        <p>{lost ? `${account.name} signed this install out, so its models stopped working. Sign in again to keep using them.`
          : account.kind === 'device_login' ? `Signed in${account.saved_at ? ` · ${shortDate(account.saved_at)}` : ''}. It renews by itself.`
            : account.kind === 'setup_token' ? `Setup token · ${saved}` : `API key · ${account.state === 'unchecked' ? `${saved} It has not passed a live test yet; the first model test checks it.` : saved}`}</p>
      </div>
    </header>
    <div className="st-account-foot">
      <div className="st-account-used"><span>Used by</span><b>{account.used_by.length ? listRoles(account.used_by) : 'No role yet'}</b>
        <a className="st-link" href={pageHref('models')}>{account.used_by.length ? 'Change in Models' : 'Pick models'}</a></div>
      <div className="st-account-actions">
        {!lost && <button type="button" className="st-btn sm" disabled={!!action.busy} onClick={test}>{action.busy === 'test' ? 'Testing…' : 'Test'}</button>}
        {signs
          ? <button type="button" className={lost ? 'st-btn sm primary' : 'st-btn sm'} disabled={!!action.busy} onClick={signIn}>Sign in again</button>
          : !replacing && <button type="button" className="st-btn sm" onClick={() => { setReplacing(true); setResult(undefined); action.clear() }}>Replace</button>}
        <button type="button" className="st-btn sm danger" disabled={!!action.busy} onClick={() => setConfirmRemove(true)}>Remove</button>
      </div>
    </div>
    {replacing && <div className="st-account-connect">
      <label className="st-hint" htmlFor={inputId}>A new {noun}. The saved one stays in use until the new one passes its test.</label>
      {secretForm}
    </div>}
    {feedback}

  </article>

  return <>
    {view}
    {confirmRemove && <ConfirmDialog title={`Remove ${account.name}?`} confirmLabel="Remove" danger busy={action.busy === 'remove'}
      onCancel={() => setConfirmRemove(false)} onConfirm={remove}>
      <p>The saved {noun} is erased from memory at once. {account.used_by.length
        ? <><strong>{listRoles(account.used_by)}</strong> {account.used_by.length === 1 ? 'uses' : 'use'} it and will stop working in every project until you connect it again or choose another model.</>
        : 'No role uses it, so nothing else changes.'}</p>
    </ConfirmDialog>}
    {signingIn && <DeviceLoginDialog account={account} onConnected={onChanged} onClose={() => setSigningIn(false)} />}
  </>
}

import { useEffect, useRef, useState, type FormEvent } from 'react'
import { ApiError } from '../api/client'
import type { Account, AccountResult, DeviceLogin } from '../api/types'
import { useApp, usePoll } from '../app-context'
import { CheckIcon, ExternalIcon } from '../icons'
import { CopyButton, Dialog, Notice } from '../kit'
import { errorWords } from '../words'
import { accountInitials } from '../format'

/** Who signs the owner in, in the words of each step. */
const SITE: Record<string, { site: string; who: string }> = {
  'codex-subscription': { site: 'ChatGPT', who: 'Codex' },
  'claude-subscription': { site: 'Claude', who: 'Claude' },
}

/** Minutes and seconds until `at`, ticking while shown. */
function useTimeLeft(at?: string) {
  const [, tick] = useState(0)
  useEffect(() => {
    if (!at) return
    const timer = setInterval(() => tick(value => value + 1), 1000)
    return () => clearInterval(timer)
  }, [at])
  if (!at) return undefined
  const seconds = Math.max(0, Math.round((Date.parse(at) - Date.now()) / 1000))
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`
}

/**
 * Signing in to a subscription in three steps, the same for every provider:
 * open the provider's page, pass a code between the two, done. Codex shows a
 * code here to enter there and finishes by itself once approved; Claude shows
 * a code there to paste here. Opening it asks the service to start; closing
 * it while it waits cancels the sign-in. An install that cannot sign in to
 * Claude itself, or an owner who has a setup token already, pastes the token
 * instead. Used from Accounts and from Overview.
 */
export function DeviceLoginDialog({ account, onConnected, onClose }: { account: Account; onConnected: () => void; onClose: () => void }) {
  const { api, signedOut } = useApp()
  const [login, setLogin] = useState<DeviceLogin>()
  const [problem, setProblem] = useState<unknown>()
  const [attempt, setAttempt] = useState(0)
  const [opened, setOpened] = useState(false)
  const [code, setCode] = useState('')
  const [sending, setSending] = useState(false)
  const [result, setResult] = useState<AccountResult>()
  const [pasting, setPasting] = useState(false)
  // This memory service cannot sign in to Claude itself; only a pasted token works.
  const [legacy, setLegacy] = useState(false)
  const open = useRef(true)
  useEffect(() => () => { open.current = false }, [])
  const words = SITE[account.provider] ?? { site: account.name, who: account.name }
  const tokenOnly = account.kind === 'setup_token'

  useEffect(() => {
    let live = true
    setLogin(undefined)
    setProblem(undefined)
    setResult(undefined)
    setOpened(false)
    setCode('')
    api.startDeviceLogin(account.provider).then(started => { if (live) setLogin(started) }, error => {
      if (!live) return
      // A memory service from before the Claude sign-in: the token is pasted instead.
      if (tokenOnly && error instanceof ApiError && error.code === 'not_found') { setLegacy(true); setPasting(true) }
      else setProblem(error)
    })
    return () => { live = false }
  }, [api, account.provider, attempt, tokenOnly])

  const waiting = login?.state === 'pending' && !problem && !login.needs_code
  usePoll(waiting, () => {
    api.deviceLogin(account.provider).then(next => { if (open.current) setLogin(next) }, error => {
      if (!open.current) return
      if (error instanceof ApiError && error.code === 'sign_in_required') signedOut()
      else setProblem(error)
    })
  })

  const approved = login?.state === 'approved' || !!result?.changed
  useEffect(() => {
    if (!approved) return
    onConnected()
    const timer = setTimeout(onClose, 1800)
    return () => clearTimeout(timer)
    // The parent passes new functions on every render; only the approval itself should trigger this.
  }, [approved])

  const close = () => {
    if (login?.state === 'pending' && !approved) void api.cancelDeviceLogin(account.provider).catch(() => undefined)
    onClose()
  }
  const send = async (event: FormEvent) => {
    event.preventDefault()
    if (!code.trim()) { setProblem(new ApiError('secret_missing', 422)); return }
    setSending(true)
    setProblem(undefined)
    try {
      const answer = await api.sendLoginCode(account.provider, code.trim())
      setResult(answer)
      if (!answer.changed) setCode('')
    } catch (error) {
      setProblem(error)
    } finally {
      setSending(false)
    }
  }
  const refused = !!result && !result.changed
  const stopped = !!problem && !login || refused || (!!login && login.state !== 'pending' && !approved)
  const left = useTimeLeft(login?.state === 'pending' ? login.expires_at : undefined)
  const step = approved ? 3 : login?.needs_code ? (opened ? 2 : 1) : login?.user_code ? 2 : 1

  if (pasting) return <PasteToken account={account} onConnected={onConnected} onClose={onClose}
    onSignIn={legacy ? undefined : () => { setPasting(false); setAttempt(value => value + 1) }} />

  return <Dialog title={`Sign in to ${account.name}`} onClose={close} testId="device-login" actions={<>
    {tokenOnly && !approved && <button type="button" className="st-link st-signin-alt" onClick={() => {
      if (login?.state === 'pending') void api.cancelDeviceLogin(account.provider).catch(() => undefined)
      setPasting(true)
    }}>Have a setup token already? Paste it instead</button>}
    <button type="button" className="st-btn" data-autofocus={!stopped && !login?.needs_code || undefined} onClick={close}>{approved ? 'Done' : stopped ? 'Close' : 'Cancel'}</button>
    {login?.needs_code && !approved && !stopped && <button type="submit" form="signin-code" className="st-btn primary" disabled={sending || !opened}>{sending ? 'Signing in…' : 'Connect'}</button>}
    {stopped && <button type="button" className="st-btn primary" data-autofocus onClick={() => setAttempt(value => value + 1)}>{login?.needs_code ? 'Start again' : 'Get a new code'}</button>}
  </>}>
    <div className="st-signin-head">
      <span className="st-signin-badge" aria-hidden="true">{accountInitials(account.name)}</span>
      <p>{account.provider === 'codex-subscription' ? 'For Writer and Judge. Calls are included in your subscription.' : 'For Writer and Judge. Your own install only.'}</p>
    </div>
    <ol className="st-stepper" aria-label="Steps">
      {[`Open ${words.site}`, login?.needs_code ? 'Paste the code' : 'Enter the code', 'Done'].map((name, index) => (
        <li key={name} className={index + 1 < step ? 'done' : index + 1 === step ? 'on' : undefined} aria-current={index + 1 === step ? 'step' : undefined}>
          <i aria-hidden="true" /><span>{index + 1}. {name}</span>
        </li>
      ))}
    </ol>
    {!login && !problem && <p role="status" className="st-inline"><span className="st-spinner" aria-hidden="true" />Getting a link from {words.who}…</p>}
    {!!problem && <Notice tone="bad" role="alert">{errorWords(problem)}</Notice>}
    {login && (login.state === 'pending' || approved) && !refused && <div className="st-device">
      {login.verification_url && !approved && <div className={`st-signin-step${opened || login.user_code ? ' done' : ''}`}>
        <span className="st-signin-check" aria-hidden="true">{(opened || !!login.user_code) && <CheckIcon size={13} />}</span>
        <div>
          <strong>{login.needs_code ? (opened ? `${words.site} opened in a new tab` : `Open ${words.site} and approve`) : `Open ${words.site} and sign in`}</strong>
          <span>{login.needs_code ? `Approve there. ${words.site} then shows a code.` : 'Then enter the code below there.'}</span>
        </div>
        <a className={opened || login.user_code ? 'st-btn sm ghost' : 'st-btn sm primary'} href={login.verification_url} target="_blank" rel="noreferrer noopener" data-testid="device-link"
          data-autofocus={login.needs_code && !opened || undefined} onClick={() => setOpened(true)}>
          {opened ? 'Open again' : `Open ${words.site}`} <ExternalIcon size={13} />
        </a>
      </div>}
      {login.user_code && !approved && <div className="st-device-step">
        <span>Enter this code there{left && <span className="st-faint"> · {left} left</span>}</span>
        <div className="st-device-code"><code data-testid="device-code">{login.user_code}</code><CopyButton text={login.user_code} label="Copy code" /></div>
      </div>}
      {login.needs_code && !approved && <form id="signin-code" className="st-signin-code" onSubmit={event => void send(event)}>
        <label htmlFor="signin-code-input">Paste the code {words.site} shows{left && <span className="st-faint"> · {left} left</span>}</label>
        <input id="signin-code-input" autoComplete="off" spellCheck={false} value={code} disabled={!opened || sending}
          placeholder={opened ? 'Paste the code here' : `Open ${words.site} first`} data-autofocus={opened || undefined} onChange={event => setCode(event.target.value)} />
        <p className="st-hint">The service finishes the sign-in itself and runs one test call. No command line, nothing to copy back.</p>
      </form>}
      {approved
        ? <Notice tone="ok" role="status">Signed in. {account.name} is connected.{result?.message && result.tested !== 'passed' ? ` ${result.message}` : ''}</Notice>
        : !login.needs_code && <p role="status" className="st-inline"><span className="st-spinner" aria-hidden="true" />Waiting for you to approve. This page finishes by itself.</p>}
    </div>}
    {refused && <Notice tone="bad" role="alert">{result.message}{result.next && ` ${result.next}`}</Notice>}
    {!problem && login?.state === 'expired' && <Notice tone="warn" role="alert">The code ran out before it was approved. Get a new code and try again.</Notice>}
    {!problem && !refused && login?.state === 'failed' && <Notice tone="bad" role="alert">{account.name} did not finish the sign-in. Get a new code and try again.</Notice>}
    {!problem && login?.state === 'none' && <Notice tone="warn" role="alert">This sign-in is no longer waiting. Get a new code and try again.</Notice>}
  </Dialog>
}

/** The fallback: a setup token made elsewhere, pasted and tested here. */
function PasteToken({ account, onConnected, onClose, onSignIn }: { account: Account; onConnected: () => void; onClose: () => void; onSignIn?: () => void }) {
  const { api } = useApp()
  const [token, setToken] = useState('')
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<unknown>()
  const [result, setResult] = useState<AccountResult>()
  const save = async (event: FormEvent) => {
    event.preventDefault()
    if (!token.trim()) { setProblem(new ApiError('secret_missing', 422)); return }
    setBusy(true)
    setProblem(undefined)
    try {
      const answer = await api.saveKey(account.provider, token.trim())
      setResult(answer)
      if (answer.changed) { setToken(''); onConnected() }
    } catch (error) {
      setProblem(error)
    } finally {
      setBusy(false)
    }
  }
  const done = !!result?.changed
  return <Dialog title={`Paste a ${account.name} setup token`} onClose={onClose} testId="paste-token" actions={<>
    {onSignIn && !done && <button type="button" className="st-link st-signin-alt" onClick={onSignIn}>Sign in with {account.name.replace(/ subscription$/, '')} instead</button>}
    <button type="button" className="st-btn" onClick={onClose}>{done ? 'Done' : 'Cancel'}</button>
    {!done && <button type="submit" form="paste-token-form" className="st-btn primary" disabled={busy}>{busy ? 'Saving…' : 'Test and save'}</button>}
  </>}>
    <form id="paste-token-form" className="st-signin-code" onSubmit={event => void save(event)}>
      <label htmlFor="paste-token-input">Setup token</label>
      <input id="paste-token-input" type="password" autoComplete="off" spellCheck={false} value={token} data-autofocus
        aria-label={`${account.name} token`} placeholder="Paste the token" onChange={event => setToken(event.target.value)} />
      <p className="st-hint">Make one on any computer with Claude Code: run <code>claude setup-token</code> and paste what it prints. It is kept encrypted and never shown again.</p>
    </form>
    {!!problem && <Notice tone="bad" role="alert">{errorWords(problem)}</Notice>}
    {result && (result.tested === 'failed'
      ? <Notice tone="bad" role="alert">{result.message}{result.next && ` ${result.next}`}</Notice>
      : <Notice tone={result.tested === 'passed' ? 'ok' : 'info'} role="status">{result.message}{result.next && ` ${result.next}`}</Notice>)}
  </Dialog>
}

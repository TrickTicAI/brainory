import { useState } from 'react'
import { useAction, useApp, useLoad, usePoll } from '../app-context'
import { LoadError, Notice, Row } from '../kit'
import { errorWords } from '../words'

function attemptTime(iso: string) {
  return `${new Date(iso).toLocaleString('en-GB', { day: 'numeric', month: 'short', year: 'numeric', hour: '2-digit', minute: '2-digit', timeZone: 'UTC', hour12: false })} UTC`
}

export function CliVersion({ provider }: { provider: string }) {
  const { api } = useApp()
  const { state, busy, reload, set } = useLoad(app => app.api.cliStatus(provider))
  const action = useAction()
  const [mode, setMode] = useState<'follow_latest' | 'stay'>()
  const [version, setVersion] = useState<string>()
  usePoll(state.status === 'ready' && !!state.data && state.data.managed && !action.busy, reload)
  if (state.status === 'loading') return <Row label="CLI version" description="Checking the installed version…" />
  if (state.status === 'error') return <LoadError error={state.error} onRetry={reload} busy={busy} />
  const status = state.data
  if (!status) return <Row label="CLI version" description="This install uses an explicitly configured executable." />
  const choice = mode ?? status.policy.mode
  const selected = version ?? (status.policy.mode === 'stay' ? status.policy.version : '')
  const save = () => action.run('policy', async () => {
    const policy = choice === 'stay' ? { mode: 'stay' as const, version: selected.trim() } : { mode: 'follow_latest' as const }
    set(await api.setCliPolicy(provider, policy, status.revision))
    setMode(undefined)
    setVersion(undefined)
  })
  return <>
    <Row label="CLI version" description={<>
      {!status.managed ? 'This install uses an explicitly configured executable. Save a version policy to let Memory manage updates.' : status.in_use ? `Version ${status.in_use} is in use.` : 'No version has qualified yet.'}
      {' '}{status.last_check ? `Last attempt ${attemptTime(status.last_check)}.` : 'Waiting for the startup check.'}
      {status.next_check && <> Next attempt {attemptTime(status.next_check)}.</>}
      {status.check_outcome === 'running' && <> A check started; its result has not been recorded yet.</>}
    </>} />
    {status.candidate && <Notice tone={status.refused ? 'warn' : 'info'}>
      Version {status.candidate} {status.refused ? 'was refused.' : 'is waiting.'} {status.reason}
    </Notice>}
    {!status.candidate && status.reason && <Notice tone={status.refused ? 'warn' : 'info'}>{status.reason}</Notice>}
    <Row label="Updates" description="Memory checks new versions before using them. Work already running keeps its version.">
      <select aria-label={`${provider} version policy`} value={choice} onChange={e => setMode(e.target.value as 'follow_latest' | 'stay')}>
        <option value="follow_latest">Follow latest</option><option value="stay">Stay on a chosen version</option>
      </select>
      {choice === 'stay' && <input aria-label={`${provider} chosen version`} value={selected} onChange={e => setVersion(e.target.value)} placeholder="Exact version" />}
      <button className="st-btn" type="button" disabled={!!action.busy || (choice === 'stay' && !selected.trim())} onClick={save}>
        {action.busy ? 'Saving…' : 'Save version policy'}
      </button>
    </Row>
    {action.error && <Notice tone="bad" role="alert">{errorWords(action.error.error)}</Notice>}
  </>
}

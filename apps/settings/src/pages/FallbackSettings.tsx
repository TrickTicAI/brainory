import type { RoleConfig } from '../api/types'
import { useAction, useApp, useLoad, usePoll } from '../app-context'
import { LoadError, Notice, Row } from '../kit'
import { errorWords } from '../words'

/** Uses the ordinary draft/test flow, so a backup has the same mode checks as a primary. */
export function FallbackSettings({ config }: { config: RoleConfig }) {
  const { api } = useApp()
  const action = useAction()
  const load = useLoad(app => app.api.fallback(config.role), config.role)
  usePoll(load.state.status === 'ready' && load.state.data.configurations.some(c => c.enabled), load.reload)
  if (load.state.status === 'loading') return null
  if (load.state.status === 'error') return <LoadError error={load.state.error} onRetry={load.reload} busy={load.busy} />
  const value = load.state.data
  const enabled = value.configurations.some(c => c.enabled)
  const backupAccount = config.choices.find(c => c.models.some(m => m.choice === config.draft?.choice))?.provider
  const testedBackup = config.draft?.state === 'passed' && !!config.applied && (backupAccount === undefined || backupAccount !== config.applied.provider)
  const set = (on: boolean) => action.run('fallback', async () => {
    load.set(await api.setFallback(config.role, value.revision, on, config.draft?.choice))
  })
  const state = value.configurations.find(c => c.state !== 'primary')?.state ?? 'primary'
  const status = !enabled ? 'Disabled. The primary model handles every call.'
    : state === 'primary_changed' ? 'The primary changed. Test and enable a backup for the new primary.'
      : state === 'waiting' ? 'Both accounts are paused. Saves and audits remain queued.'
        : state === 'backup' ? 'The primary account is paused. Queued work can use the backup.'
          : 'The primary is available. The backup is on standby.'
  return <div data-testid={`fallback-${config.role}`}>
    <Row label="Background backup" description={<>{status} {value.configurations[0] && <>Backup: <b>{value.configurations[0].backup.model}</b>. </>}
      To choose a backup, open Change, select a model from another account and test it, then enable it here. Writer and Judge must remain independent.</>}>
      {enabled && <button className="st-btn" disabled={!!action.busy} onClick={() => set(false)}>Disable backup</button>}
      <button className="st-btn" disabled={!!action.busy || !testedBackup}
        onClick={() => set(true)}>Use tested choice as backup</button>
    </Row>
    {value.configurations.length > 0 && <ul aria-label="Backup applicability">{value.configurations.map(c => <li key={c.surface}>
      {c.surface}: {c.enabled ? 'Enabled' : 'Disabled'}; {c.applicable === true ? 'applicable to this primary' : c.applicable === false ? 'not applicable' : 'applicability unavailable'}.
      {c.reason === 'primary_credential_changed' && ' The primary account reference changed. Re-test and explicitly enable the backup to bind it to the current primary.'}
      {c.reason === 'primary_configuration_changed' && ' The primary configuration changed. Re-test before enabling.'}
      {c.reason === 'primary_unconfigured' && ' Configure a primary first.'}
    </li>)}</ul>}
    {action.error && <Notice tone="bad" role="alert">{errorWords(action.error.error)}</Notice>}
    {value.attempts.length > 0 && <details><summary>Recent background attempts</summary>
      <ul>{value.attempts.map(attempt => <li key={attempt.id}>
        {attempt.provider} / {attempt.model}: {attempt.state}{attempt.routing?.position === 1 && ` (backup: ${attempt.routing.reason})`}
        {attempt.failure && ` — ${attempt.failure.class}`}
      </li>)}</ul>
    </details>}
  </div>
}

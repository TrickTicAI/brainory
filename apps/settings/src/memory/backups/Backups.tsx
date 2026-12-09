import { useState } from 'react'
import { StorageIcon } from '../../icons'
import { PageHeader } from '../../kit'
import { Ghost, NeedsUpdate } from '../../ui/parts'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
import { Action, Unavailable, available, checked } from '../settings/operations'
import { type Backup, type BackupConfig, type Configuration, restoreLabel, validConfiguration } from './types'
const source = '/api/v1/operations/backups'
export function Backups(props: PanelProps) {
  const { client, caps } = props
  const [draft, setDraft] = useState<Configuration>()
  const resource = useResource('backup-config', async (signal) => {
    if (!available(caps, 'GET', `${source}/config`)) return null
    const d = (await client.request<BackupConfig>('/operations/backups/config', signal)).data
    return checked(d, validConfiguration(d?.configuration))
  })
  return (
    <section className="memory-operations ui-page">
      <PageHeader icon={<StorageIcon />} tone="work" title="Storage & recovery">
        Backups of your memory, where they go, and proof that they restore.
      </PageHeader>
      {resource.loading && <p role="status" className="ui-muted">Loading recovery settings…</p>}
      {resource.error !== undefined && <Failure error={resource.error} retry={resource.refresh} />}
      {resource.data === null && (
        <NeedsUpdate part="storage">
          <div className="ui-grid ui-cols-3">
            {['Schedule', 'Kept', 'Offsite copy'].map((n) => (
              <div key={n} className="st-card ui-pad ui-stat-mini"><span className="ui-eyebrow">{n}</span><Ghost w="55%" h={22} /></div>
            ))}
          </div>
          <section className="st-card ui-pad">
            <h3 className="ui-card-title">Backup history</h3>
            {[0, 1, 2, 3].map((i) => <i key={i} className="ui-ghost-row" />)}
          </section>
        </NeedsUpdate>
      )}
      {resource.data && (
        <Editor
          {...props}
          initial={resource.data}
          draft={draft ?? resource.data.configuration}
          setDraft={setDraft}
          refresh={resource.refresh}
        />
      )}
    </section>
  )
}
function Editor({
  initial,
  draft,
  setDraft,
  refresh,
  ...props
}: PanelProps & {
  initial: BackupConfig
  draft: Configuration
  setDraft: (c: Configuration) => void
  refresh: () => void
}) {
  const { client, caps } = props
  const saved = initial.configuration
  const dirty = JSON.stringify(draft) !== JSON.stringify(saved)
  const patch = (v: Partial<Configuration>) => setDraft({ ...draft, ...v })
  const target = draft.nextcloud
  const scopeKnown = initial.recovery_scope === 'memory_only' || initial.recovery_scope === 'whole_hub'
  const ready =
    scopeKnown && !dirty && Boolean(saved.nextcloud?.enabled && saved.nextcloud.credential_secret_ref)
  const history = useResource('backup-history', async (signal) => {
    if (!available(caps, 'GET', source)) return null
    const d = (await client.request<{ items: Backup[] }>('/operations/backups?limit=50', signal)).data
    return checked(
      d,
      Array.isArray(d?.items) &&
        d.items.length <= 50 &&
        d.items.every((b) => typeof b.id === 'string' && typeof b.status === 'string'),
    )
  })
  const reload = () => {
    refresh()
    history.refresh()
  }
  return (
    <>
      <section className="st-card ui-pad">
      <p>
        <strong>
          {initial.recovery_scope === 'whole_hub'
            ? 'Whole-system backup — includes data beyond Memory'
            : initial.recovery_scope === 'memory_only'
              ? 'Memory-only backup for the selected scope'
              : 'Backup coverage is unverified; changes are unavailable.'}
        </strong>
      </p>
      <p>
        Active schedule: {saved.enabled ? `every ${saved.interval_seconds / 3600} hours` : 'off'}. Keep{' '}
        {saved.retention_count} backups. Offsite target:{' '}
        {saved.nextcloud?.enabled ? saved.nextcloud.base_url : 'not configured'}.
      </p>
      </section>
      <section className="st-card ui-pad">
      <form onSubmit={(e) => e.preventDefault()}>
        <fieldset>
          <legend>Backup draft</legend>
          <label>
            <input
              type="checkbox"
              checked={draft.enabled}
              onChange={(e) => patch({ enabled: e.target.checked })}
            />
            Scheduled backups
          </label>
          <label>
            Backup contents
            <select
              value={draft.backup_kind}
              onChange={(e) => patch({ backup_kind: e.target.value as Configuration['backup_kind'] })}
            >
              <option value="database">Database</option>
              <option value="full">Database and artifacts</option>
            </select>
          </label>
          <p>Database restore evidence does not by itself verify recovery of artifacts.</p>
          <label>
            Interval in hours
            <input
              type="number"
              min="1"
              max="168"
              value={draft.interval_seconds / 3600}
              onChange={(e) => patch({ interval_seconds: Number(e.target.value) * 3600 })}
            />
          </label>
          <label>
            Backups to retain
            <input
              type="number"
              min="1"
              max="365"
              value={draft.retention_count}
              onChange={(e) => patch({ retention_count: Number(e.target.value) })}
            />
          </label>
          <label>
            <input
              type="checkbox"
              checked={draft.verify_restore}
              onChange={(e) => patch({ verify_restore: e.target.checked })}
            />
            Request isolated restore verification
          </label>
          <label>
            <input
              type="checkbox"
              checked={Boolean(target?.enabled)}
              onChange={(e) =>
                patch({
                  nextcloud: {
                    kind: 'nextcloud_webdav',
                    base_url: '',
                    username: '',
                    backup_path: 'memory-backups',
                    credential_secret_ref: '',
                    ...target,
                    enabled: e.target.checked,
                  },
                })
              }
            />
            Use offsite storage
          </label>
          {target && (
            <>
              {(['base_url', 'username', 'backup_path', 'credential_secret_ref'] as const).map((field, i) => (
                <label key={field}>
                  {
                    ['Offsite HTTPS URL', 'Storage account', 'Backup folder', 'Server credential reference'][
                      i
                    ]
                  }
                  <input
                    value={target[field]}
                    autoComplete="off"
                    maxLength={500}
                    onChange={(e) => patch({ nextcloud: { ...target, [field]: e.target.value } })}
                  />
                </label>
              ))}
            </>
          )}
          <p>
            Use a server-managed credential reference. Stored passwords and encryption keys are never shown.
          </p>
        </fieldset>
      </form>
      <p role="status">
        {dirty
          ? 'Unsaved draft — runs use only the active configuration. Save or discard before running.'
          : 'Draft matches saved configuration.'}
      </p>
      <Action
        {...props}
        value={initial}
        action="save"
        path="/operations/backups/config"
        source={`${source}/config`}
        method="PUT"
        label="Save backup settings"
        body={draft}
        disabled={!dirty || !scopeKnown || !validConfiguration(draft)}
        refresh={reload}
        onDone={reload}
      />
      <button type="button" className="st-btn sm ghost" disabled={!dirty} onClick={() => setDraft(saved)}>
        Discard backup draft
      </button>
      {!ready && (
        <p>
          Save an enabled offsite target before testing or running. The scheduled toggle does not prevent an
          on-demand backup.
        </p>
      )}
      <Action
        {...props}
        value={initial}
        action="test_connection"
        path="/operations/backups/test-connection"
        source={`${source}/test-connection`}
        label="Test offsite connection"
        disabled={!ready}
        refresh={reload}
      />
      {initial.latest_connection_check && (
        <p>
          Last offsite check: {initial.latest_connection_check.status} ·{' '}
          {initial.latest_connection_check.checked_at}. An unreachable target needs its connection or
          credential repaired.
        </p>
      )}
      <Action
        {...props}
        value={initial}
        action="run"
        path="/operations/backups/run"
        source={`${source}/run`}
        label="Back up now"
        disabled={!ready}
        refresh={reload}
      />
      <Action
        {...props}
        value={initial}
        action="retention"
        path="/operations/retention/run"
        source="/api/v1/operations/retention/run"
        label="Run retention"
        disabled={dirty || !scopeKnown}
        confirm="Apply the active retention policy to the displayed recovery scope? Retained copies remain until their recorded expiration."
        refresh={reload}
      />
      </section>
      <section className="st-card ui-pad">
      <div className="ui-row-head"><h3>Backup history</h3>
      <button type="button" className="st-btn sm" onClick={history.refresh}>Refresh backup history</button></div>
      {history.loading && <p>Loading backup history…</p>}
      {history.error !== undefined && <Failure error={history.error} retry={history.refresh} />}
      {history.data === null && <Unavailable />}
      {history.data?.items.length === 0 && <p>No backups yet.</p>}
      {history.data?.items.map((b) => (
        <article className="memory-operation" key={b.id}>
          <h4>
            {b.backup_kind} · {b.status}
          </h4>
          <p>
            {b.started_at} · {b.byte_count ?? 'Unknown'} bytes
          </p>
          <p>{restoreLabel(b)}</p>
          <p>Retained until: {b.retained_until ?? 'not reported'}</p>
          {b.stages?.map((s) => (
            <p key={s.stage}>
              {s.stage}: {s.status} (attempt {s.attempt})
            </p>
          ))}
          {b.status === 'failed' && (
            <p>
              Repair the failing target or credential, test the connection, then request a new backup.
              Existing archives are retained according to policy.
            </p>
          )}
        </article>
      ))}
      </section>
    </>
  )
}
